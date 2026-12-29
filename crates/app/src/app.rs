//! composition root：一个 agent 会话、一个窗口注册表、全局菜单与动作；各窗口按需装配。

use std::{
    cell::Cell,
    collections::BTreeMap,
    env,
    future::Future,
    path::Path,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use fluxdown_protocol::{
    AgentEvent, DaemonEvent, DaemonRuntimeStatsDto, ServiceEvent, ShellStatusDto,
    capture_link::{SystemOpenCaptureCall, SystemOpenTarget, system_open_capture_calls},
};
use fluxdown_ui_account::AccountHost;
use fluxdown_ui_downloads::DownloadView;
use fluxdown_ui_i18n::{I18nCatalog, I18nError, Translator, system_locale};
use fluxdown_ui_settings::{SettingsStore, SettingsView, SlotVisibility, component_locale};
use fluxdown_ui_shell::ShellView;
use gpui::{App, AppContext as _, Entity, Global, WeakEntity};
use tokio::sync::{mpsc, oneshot};

use crate::agent_client::{
    AgentClient, AgentClientConfig, AgentClientError, AgentClientEvent, CaptureReply,
    capture_rpc_outcome_unknown,
};
use crate::assets::DesktopAssets;
use crate::instance_ipc::{self, ActivateMessage, ActivationRequest, Endpoint};
use crate::launch::{self, LaunchOptions};
use crate::lifecycle::{self, UiHolds};
use crate::service_bootstrap::ServiceBootstrap;
use crate::session::{AgentSession, SessionSignal, TaskLaunchBootstrap, attach};
use crate::settings_port::AgentSettingsPort;
use crate::windows::WindowRegistry;

/// 事件泵单次批量上限。
const EVENT_BATCH: usize = 256;
/// 次实例等待刚启动主实例的 IPC 端点就绪、或等待旧主实例释放锁的最长时间。
const ACTIVATION_RETRY_TIMEOUT: Duration = Duration::from_secs(5);
const ACTIVATION_RETRY_INTERVAL: Duration = Duration::from_millis(50);
/// `--after-update` / `--relaunch`：旧桌面进程随 agent 整体退出而退出，等它释放单实例锁的最长
/// 时间与轮询间隔。
const AFTER_UPDATE_LOCK_WAIT: Duration = Duration::from_secs(30);
const AFTER_UPDATE_LOCK_INTERVAL: Duration = Duration::from_millis(100);
/// agent 拉起的确认 / 进度界面（`--capture` / `--progress-task`）等旧主实例释放单实例锁的最长
/// 时间：agent 只在没有 UI 连接时拉起，正在退出的旧实例会在此期间释放；仍在运行（只是在重连
/// agent）的旧实例则超时后照常接收转发。
const AGENT_LAUNCH_LOCK_WAIT: Duration = Duration::from_secs(5);

/// 桌面入口完成后的进程语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunOutcome {
    Completed,
    NoPrimary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureSubmissionFailure {
    Single,
    SingleUnknown,
    BatchNotAdded(usize),
    /// At least one result is unknown; count only URLs confirmed not added and not reported.
    BatchUnknown {
        not_added: usize,
    },
    Routed {
        notice: &'static str,
        not_added: usize,
        unknown: bool,
    },
}

pub(crate) type CaptureSubmission = oneshot::Receiver<Option<CaptureSubmissionFailure>>;

/// 任何协调故障都必须阻止第二个 UI 启动。
#[derive(Debug, thiserror::Error)]
pub(crate) enum AppError {
    #[error(transparent)]
    I18n(#[from] I18nError),
    #[error("FluxDown desktop instance lock unavailable")]
    InstanceLock(#[source] std::io::Error),
    #[error("FluxDown desktop activation unavailable")]
    Activation(#[source] instance_ipc::SendError),
    #[error("FluxDown desktop activation listener unavailable")]
    ActivationListener(#[source] std::io::Error),
    #[error("FluxDown agent client could not start")]
    AgentClient(#[source] AgentClientError),
}

enum LaunchDisposition {
    Primary(launch::InstanceLock),
    Activated,
    NoPrimary,
}

/// 跨窗口共享的应用状态（composition root 独有）。
pub(crate) struct Desktop {
    pub translator: Entity<Translator>,
    pub session: Entity<AgentSession>,
    pub client: Arc<AgentClient>,
    pub settings_store: Entity<SettingsStore>,
    /// 账户 / 设备 / 局域网配对状态：设置页与「添加设备」对话框共享。
    pub account_host: Entity<AccountHost>,
    /// 设置侧栏「推介有奖」页的可见性（已登录 + 设备本地偏好），设置窗口与命令面板共用。
    pub referral_visibility: Entity<SlotVisibility>,
    /// 主窗口内的下载页（主窗口关闭后失效）。
    pub main_downloads: Option<WeakEntity<DownloadView>>,
    /// 主窗口内的离线下载页（主窗口关闭后失效）：新建下载窗口「下载到 → 云端离线下载」经它新建。
    pub main_offline: Option<WeakEntity<fluxdown_ui_offline::OfflineView>>,
    pub main_shell: Option<WeakEntity<ShellView>>,
    /// 主窗口右侧面板里的 AI 助手（主窗口关闭后失效）：命令面板「问 AI 助手」据此提问。
    pub main_assistant: Option<WeakEntity<fluxdown_ui_assistant::AssistantView>>,
    /// 云端开放了 AI 助手入口（`AgentSnapshot.assistant.visible`）：为 false 时状态栏按钮、命令面板
    /// 与设置页的助手开关一律隐藏。变化只经 [`crate::activity::set_assistant_visible`] 写入。
    pub assistant_visible: bool,
    /// 当前 agent 支持离线下载且云端对本构建开放入口。变化只经
    /// [`crate::activity::set_offline_supported`] 写入。
    pub offline_supported: bool,
    /// 设置窗口内的设置页（窗口关闭后失效）：命令面板据此定位设置项。
    pub settings_view: Option<WeakEntity<SettingsView>>,
    /// 最新运行时统计（关窗 / 退出提示用）。
    pub runtime_stats: DaemonRuntimeStatsDto,
    /// agent 托盘可用性与驻留策略：决定关闭主窗口是只退出界面还是完全退出。
    pub shell: ShellStatusDto,
    /// 已进入退出流程：窗口关闭回调不再重复触发退出。
    pub quitting: bool,
    /// 主窗口的内容（主界面与首次安装引导），见 [`crate::onboarding::is_active`]。
    pub main_view: Option<WeakEntity<crate::onboarding::MainView>>,
}

impl Global for Desktop {}

impl Desktop {
    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn global_mut(cx: &mut App) -> &mut Self {
        cx.global_mut::<Self>()
    }

    pub fn active_task_count(cx: &App) -> u32 {
        Self::global(cx).runtime_stats.active_tasks
    }

    /// 当前偏好：`SettingsStore` 的读视图（agent 快照 / 事件 + 本进程尚未回执的本地写入）。
    pub fn preferences(cx: &App) -> &BTreeMap<String, serde_json::Value> {
        Self::global(cx).settings_store.read(cx).preferences()
    }

    pub fn pref(cx: &App, key: &str) -> Option<serde_json::Value> {
        Self::preferences(cx).get(key).cloned()
    }

    /// 写偏好：界面状态由偏好派生，任何改动偏好派生状态的入口都只写这里，
    /// 由 [`observe_preferences`] 统一投影，避免「内存已改、偏好未写」被下一次快照回弹。
    pub fn set_pref(cx: &mut App, key: &str, value: serde_json::Value) {
        let store = Self::global(cx).settings_store.clone();
        store.update(cx, |store, cx| store.set_pref(key, value, cx));
    }
}

pub(crate) fn run() -> Result<RunOutcome, AppError> {
    let mut launch = LaunchOptions::from_args(env::args().skip(1));
    let plain = launch.is_plain();
    let token_path = agent_token_path();
    let instance_dir = launch::instance_dir(&token_path);
    let endpoint = Endpoint::for_instance_dir(&instance_dir);
    let lock_wait = if launch.after_update || launch.relaunch {
        Some(AFTER_UPDATE_LOCK_WAIT)
    } else if launch.agent_initiated() {
        Some(AGENT_LAUNCH_LOCK_WAIT)
    } else {
        None
    };
    let mut message = take_launch_activation(&mut launch);
    let _instance_lock = match acquire_or_activate(
        &instance_dir,
        &endpoint,
        &message,
        launch.activate_existing,
        lock_wait,
    )? {
        LaunchDisposition::Primary(lock) => lock,
        LaunchDisposition::Activated => {
            log::info!("another desktop instance is primary; request forwarded, exiting");
            return Ok(RunOutcome::Completed);
        }
        LaunchDisposition::NoPrimary => {
            log::info!("--activate-existing without a primary instance; exiting");
            return Ok(RunOutcome::NoPrimary);
        }
    };
    let (activate_tx, mut activate_rx) = mpsc::channel::<ActivationRequest>(16);
    // Unix sockets can bind before Tokio starts, so parallel starters are queued immediately.
    #[cfg(unix)]
    let listener =
        instance_ipc::Listener::bind(endpoint.clone()).map_err(AppError::ActivationListener)?;
    let agent_config = AgentClientConfig {
        rpc_url: match env::var("FLUXDOWN_AGENT_URL") {
            Ok(url) => Some(url),
            Err(env::VarError::NotPresent) => None,
            Err(env::VarError::NotUnicode(_)) => {
                return Err(AppError::AgentClient(AgentClientError::Configuration(
                    "FLUXDOWN_AGENT_URL is not valid UTF-8".to_owned(),
                )));
            }
        },
        bearer_path: token_path,
    };

    let catalog = I18nCatalog::load_embedded()?;
    let translator = catalog.translator(&system_locale());
    let locale = component_locale(translator.locale()).to_owned();

    let bootstrap = Arc::new(ServiceBootstrap::new());
    let (agent_client, mut agent_events) =
        AgentClient::start(agent_config, bootstrap.clone()).map_err(AppError::AgentClient)?;
    #[cfg(unix)]
    agent_client.spawn_background(listener.listen(activate_tx));
    #[cfg(windows)]
    start_windows_listener(&agent_client, endpoint, activate_tx)
        .map_err(AppError::ActivationListener)?;
    let captures = take_message_captures(&mut message);
    let capture_batch = captures.as_ref().is_some_and(|captures| captures.batch);
    let launch_submission =
        captures.map(|captures| submit_captures_detached(&agent_client, captures));
    let mut progress_task = message.progress_task;
    let open_urls_client = agent_client.clone();
    let (native_open_tx, mut native_open_rx) = mpsc::unbounded_channel();
    let native_batch = Rc::new(Cell::new(false));
    let startup_native_batch = native_batch.clone();
    let ui_holds = UiHolds::default();
    let native_holds = ui_holds.clone();

    // GPUI 在非 macOS 默认关掉最后一个窗口即退出；必须让 lifecycle 等待在途提交。
    let application = desktop_application()
        .with_quit_mode(gpui::QuitMode::Explicit)
        .with_assets(DesktopAssets);
    application.on_open_urls(move |urls| {
        let Some(captures) = native_capture_calls(urls) else {
            return;
        };
        if captures.batch {
            native_batch.set(true);
        }
        // Register before queueing the work: a quiet quit may already have been deferred.
        let hold = native_holds.reserve();
        let submission = submit_captures_detached(&open_urls_client, captures);
        if native_open_tx.send((hold, submission)).is_err() {
            log::debug!("native open receiver already closed");
        }
    });
    application.on_reopen(|cx| {
        if cx.has_global::<Desktop>() {
            crate::windows::main::reveal(cx);
        }
    });
    application.run(move |cx| {
        // gpui-shell 组件目录的初始化内含 `gpui_component::init`，故整体替代它并先于主题初始化；
        // 失败只让插件界面不可用（组件仍已初始化）。
        if let Err(error) = fluxdown_ui_plugin_ui::init(
            cx,
            Arc::new(crate::capability_ports::AgentPluginUiPort::new(
                agent_client.clone(),
            )),
            DesktopPaths::from_env().data_root.join("plugin-ui"),
        ) {
            log::error!("plugin desktop interfaces unavailable: {error}");
        }
        crate::logging::install_ui_watchdog(cx);
        crate::app_icon::install(cx);
        // 先定汉字字体偏好与系统文本大小再装主题：首次安装即用对的主字体、回退链与字号，不重装第二次。
        fluxdown_ui_theme::set_han_font_preference(han_font_preference(&translator), cx);
        #[cfg(windows)]
        crate::text_scale::sync(cx);
        fluxdown_ui_theme::init(cx);
        gpui_component::set_locale(&locale);
        let translator = cx.new(|_| translator);
        fluxdown_ui_plugin_ui::set_translator(cx, translator.clone());
        let session = cx.new(|cx| AgentSession::new(agent_client.clone(), cx));
        WindowRegistry::init(cx, agent_client.clone());
        cx.set_global(ui_holds);

        // 设置存储跨窗口存活：窗口关闭后防抖中的写回仍完成，快照/事件持续进入。
        let settings_store =
            cx.new(|_| SettingsStore::new(Arc::new(AgentSettingsPort::new(agent_client.clone()))));
        // Register before attach: a new snapshot must not inherit the previous host's capabilities.
        settings_store.update(cx, |_, cx| {
            cx.subscribe(
                &session,
                |store, _, _: &crate::session::SessionCapabilitiesRevoked, cx| {
                    store.set_download_diagnostics_supported(false, cx);
                },
            )
            .detach();
            cx.subscribe(&session, |store, session, signal: &SessionSignal, cx| {
                let supported = match signal {
                    SessionSignal::Snapshot(_) => {
                        let session = session.read(cx);
                        session.current_agent_snapshot().is_some()
                            && session.supports(
                                fluxdown_protocol::method::CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS,
                            )
                    }
                    SessionSignal::Event(_) => return,
                    SessionSignal::Stale
                    | SessionSignal::Fatal(_)
                    | SessionSignal::ServiceStopped
                    | SessionSignal::ServiceFailed(_) => false,
                };
                store.set_download_diagnostics_supported(supported, cx);
            })
            .detach();
        });
        attach(&session, &settings_store, cx);
        let account_host = crate::account_host::install(&translator, &session, &agent_client, cx);
        let quit_store = settings_store.clone();
        cx.on_app_quit(move |cx| {
            let calls = quit_store.update(cx, |store, _| store.drain_pending_calls());
            let shutdown = crate::lifecycle::shutdown_request_on_app_quit(cx);
            async move {
                for call in calls {
                    if let Err(error) = call.await {
                        // 退出写回尽力完成全部键，不能让首个失败阻断其余提交。
                        log::warn!("settings flush on desktop exit failed: {:?}", error.code);
                    }
                }
                if let Some(shutdown) = shutdown
                    && let Err(error) = shutdown.await
                {
                    log::warn!("shutdown request on desktop exit failed: {:?}", error.code);
                }
            }
        })
        .detach();

        crate::shortcuts::install(cx, &settings_store, &translator);
        crate::menus::install(cx, &translator);
        crate::menus::install_global_actions(cx);
        let referral_visibility = cx.new(|_| SlotVisibility::default());
        cx.set_global(Desktop {
            translator: translator.clone(),
            session: session.clone(),
            client: agent_client.clone(),
            settings_store,
            account_host,
            referral_visibility,
            main_downloads: None,
            main_offline: None,
            main_shell: None,
            main_assistant: None,
            assistant_visible: false,
            offline_supported: false,
            settings_view: None,
            runtime_stats: DaemonRuntimeStatsDto::default(),
            shell: ShellStatusDto::default(),
            quitting: false,
            main_view: None,
        });

        // 会话 → 运行时统计 / 外壳状态折叠进 Desktop。偏好不在此处理：`SettingsStore` 已订阅同一
        // 会话并叠加本地未回执编辑，外观与语言只从它投影（见 `observe_preferences`）。
        observe_preferences(cx);
        crate::account_host::bind_referral_visibility(cx);
        crate::offline_visibility::bind(&session, cx);
        after_first_snapshot(cx, crate::legacy_themes::migrate);
        cx.subscribe(&session, |_, signal, cx| match signal {
            SessionSignal::Snapshot(snapshot) => {
                #[cfg(windows)]
                crate::app_icon::agent_link_changed(true, cx);
                if let Some(body) = crate::session::agent_body(snapshot) {
                    let stats = body.daemon.runtime_stats.clone();
                    let shell = body.shell.clone();
                    let assistant_visible = body.assistant.visible;
                    let desktop = Desktop::global_mut(cx);
                    desktop.runtime_stats = stats;
                    desktop.shell = shell;
                    crate::activity::set_assistant_visible(cx, assistant_visible);
                }
            }
            SessionSignal::Event(frame) => match &frame.event {
                ServiceEvent::Agent(AgentEvent::ShellChanged(shell)) => {
                    Desktop::global_mut(cx).shell = shell.clone();
                }
                ServiceEvent::Agent(AgentEvent::AssistantChanged(state)) => {
                    crate::activity::set_assistant_visible(cx, state.visible);
                }
                ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::RuntimeStatsChanged(
                    stats,
                )))
                | ServiceEvent::Daemon(DaemonEvent::RuntimeStatsChanged(stats)) => {
                    Desktop::global_mut(cx).runtime_stats = stats.clone();
                }
                ServiceEvent::Agent(AgentEvent::DaemonSnapshotReplaced(snapshot))
                | ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::SnapshotReplaced(
                    snapshot,
                ))) => {
                    Desktop::global_mut(cx).runtime_stats = snapshot.runtime_stats.clone();
                }
                _ => {}
            },
            SessionSignal::Fatal(error) => {
                log::error!("fatal FluxDown agent error: {:?}", error.code);
            }
            SessionSignal::ServiceStopped => crate::lifecycle::service_stopped(cx),
            SessionSignal::Stale | SessionSignal::ServiceFailed(_) => {
                #[cfg(windows)]
                crate::app_icon::agent_link_changed(false, cx);
            }
        })
        .detach();

        // 事件泵：按帧批处理，一次 `update` 广播一批。
        let pump_session = session.clone();
        cx.spawn(async move |cx| {
            while let Some(batch) = next_agent_batch(&mut agent_events).await {
                cx.update(|cx| {
                    pump_session.update(cx, |session, cx| session.ingest(batch, cx));
                });
            }
        })
        .detach();

        if let Some(submission) = launch_submission {
            let task = capture_submission_task(submission, cx);
            lifecycle::keep_alive(cx, task).detach();
        }
        cx.spawn(async move |cx| {
            while let Some((hold, submission)) = native_open_rx.recv().await {
                cx.update(|cx| {
                    let task = capture_submission_task(submission, cx);
                    hold.keep_alive(cx, task).detach();
                });
            }
        })
        .detach();

        // 单实例激活通道：链接交给 agent，激活时重建 / 恢复 / 聚焦主窗口。
        let activate_client = agent_client.clone();
        cx.spawn(async move |cx| {
            while let Some(request) = activate_rx.recv().await {
                let (mut message, acknowledgement) = request.into_parts();
                cx.update(|cx| {
                    let captures = take_message_captures(&mut message);
                    let capture_batch = captures.as_ref().is_some_and(|captures| captures.batch);
                    if let Some(captures) = captures {
                        let submitted = submit_captures_detached(&activate_client, captures);
                        let task = capture_submission_task(submitted, cx);
                        lifecycle::keep_alive(cx, task).detach();
                    }
                    if message.settings {
                        crate::windows::settings::open(cx);
                    } else if message.new_download {
                        crate::windows::new_download::open_default(cx);
                    } else if message.failed_downloads {
                        crate::windows::main::reveal_failed_downloads(cx);
                    } else if message.reveals_main(capture_batch) {
                        crate::windows::main::reveal(cx);
                    }
                    if let Some(task_id) = message.progress_task {
                        drop(wait_for_task_launch(task_id, cx));
                    }
                });
                if acknowledgement.send(()).is_err() {
                    log::trace!("activation acknowledgement receiver already closed");
                }
            }
        })
        .detach();

        // 常驻能力归 agent（托盘 / 剪贴板监听 / 完成后关机执行）；这里只装界面投影。
        crate::power::install(cx);
        crate::game_mode::install(cx);
        // 引擎选择请求窗口 / 外部捕获确认（并入新建下载窗口）：跟随会话事件独立开关，
        // 不依赖主窗口存在。
        crate::windows::selection::install(cx);
        crate::windows::file_conflict::install(cx);
        crate::plugin_notices::install(cx);
        crate::plugin_contributions::install(cx);
        crate::service_notices::install(cx);
        if launch.after_update {
            after_session_settled(cx, crate::update_notices::show_installed);
        }
        crate::progress_windows::install(cx);

        if launch.settings {
            after_session_settled(cx, crate::windows::settings::open);
        } else if launch.new_download {
            after_session_settled(cx, crate::windows::new_download::open_default);
        } else if launch.failed_downloads {
            after_session_settled(cx, crate::windows::main::reveal_failed_downloads);
        } else if launch.capture_only {
            // 由 agent 为待确认交互拉起：不开主窗口；确认窗口随快照 / 事件打开，全部关闭后由
            // 窗口注册表退出。启动链接提交完成后若首个快照里已无待确认项，直接退出。
            if let Some(task_id) = progress_task.take() {
                let delivery = wait_for_task_launch(task_id, cx);
                let task = cx.spawn(async move |cx| {
                    if delivery.await.is_err() {
                        log::debug!("task window launch sender released");
                    }
                    cx.update(lifecycle::quit_ui);
                });
                lifecycle::keep_alive(cx, task).detach();
            } else {
                quit_when_nothing_to_confirm(cx);
            }
        } else if launch.minimized && !capture_batch {
            // 开机自启且托盘不可见（agent 判定没有其它入口时才拉起）：会话就绪后开最小化主窗口，
            // 新窗口不抢焦点。
            after_session_settled(cx, open_main_minimized);
        } else if progress_task.is_some() && !launch.activate_existing && !capture_batch {
            // A background launch still needs a main window in non-resident mode, but must not
            // activate the app. An explicit reveal arriving while we connect takes precedence.
            after_session_settled(cx, |cx| {
                crate::windows::main::open_unfocused(cx);
            });
        } else {
            after_session_settled(cx, move |cx| {
                let snapshot = Desktop::global(cx).session.read(cx).agent_snapshot();
                match startup_window(
                    capture_batch || startup_native_batch.get(),
                    plain,
                    bootstrap.spawned_agent(),
                    snapshot,
                ) {
                    StartupWindow::RevealMain => crate::windows::main::reveal(cx),
                    StartupWindow::UnfocusedMain => {
                        crate::windows::main::open_unfocused(cx);
                    }
                    StartupWindow::TrayOnly => quit_when_nothing_to_confirm(cx),
                }
            });
        }
        if let Some(task_id) = progress_task {
            // Older agents still use the CLI intent. Let the primary window's
            // startup decision run first so it does not cover the progress view.
            after_session_settled(cx, move |cx| {
                drop(wait_for_task_launch(task_id, cx));
            });
        }
        // 主窗口的首帧 / 快照订阅先注册，捕获确认后开，避免主窗口覆盖待确认窗口。
        // --capture 仍不创建主窗口；其空窗退出检查在异步回调里执行。
        crate::windows::new_download::install_captures(cx);
    });

    Ok(RunOutcome::Completed)
}

async fn next_agent_batch(
    events: &mut mpsc::Receiver<AgentClientEvent>,
) -> Option<Vec<AgentClientEvent>> {
    let mut batch = vec![events.recv().await?];
    // The launch handler must see the projection up to the delivery, not a
    // later row from the same UI update. Flush effects before folding that tail.
    while batch.len() < EVENT_BATCH
        && !matches!(
            batch.last(),
            Some(AgentClientEvent::UiReady(launches) | AgentClientEvent::CaptureLaunches(launches))
                if launches.iter().any(|launch| matches!(launch, fluxdown_protocol::TaskWindowLaunch::Resumed(_)))
        )
    {
        let Ok(event) = events.try_recv() else {
            break;
        };
        batch.push(event);
    }
    Some(batch)
}

fn take_launch_activation(launch: &mut LaunchOptions) -> ActivateMessage {
    ActivateMessage {
        activate: launch.activate_existing
            || (!launch.capture_only && launch.progress_task.is_none()),
        force_activate: launch.activate_existing,
        settings: launch.settings,
        new_download: launch.new_download,
        failed_downloads: launch.failed_downloads,
        progress_task: launch.progress_task.take(),
        ..ActivateMessage::default()
    }
    .with_targets(std::mem::take(&mut launch.targets))
}

/// `lock_wait` 为 `Some`（`--after-update`、agent 拉起的确认 / 进度界面）时先轮询等待旧主实例
/// 释放锁，而不是把请求转发给正在退出的旧主实例（它不会再处理请求）；超时后回退到常规的转发 /
/// 重试路径。
fn acquire_or_activate(
    instance_dir: &Path,
    endpoint: &Endpoint,
    message: &ActivateMessage,
    activate_existing: bool,
    lock_wait: Option<Duration>,
) -> Result<LaunchDisposition, AppError> {
    if let Some(wait) = lock_wait {
        let deadline = Instant::now() + wait;
        loop {
            match launch::InstanceLock::try_acquire(instance_dir).map_err(AppError::InstanceLock)? {
                Some(_lock) if activate_existing => return Ok(LaunchDisposition::NoPrimary),
                Some(lock) => return Ok(LaunchDisposition::Primary(lock)),
                None if Instant::now() < deadline => {
                    std::thread::sleep(AFTER_UPDATE_LOCK_INTERVAL);
                }
                None => {
                    log::warn!(
                        "old desktop instance still holds the lock after update; forwarding"
                    );
                    break;
                }
            }
        }
    }
    let deadline = Instant::now() + ACTIVATION_RETRY_TIMEOUT;
    loop {
        match launch::InstanceLock::try_acquire(instance_dir).map_err(AppError::InstanceLock)? {
            Some(_lock) if activate_existing => return Ok(LaunchDisposition::NoPrimary),
            Some(lock) => return Ok(LaunchDisposition::Primary(lock)),
            None => match instance_ipc::send_to_primary(endpoint, message) {
                Ok(()) => return Ok(LaunchDisposition::Activated),
                Err(error) if error.is_retryable() && Instant::now() < deadline => {
                    std::thread::sleep(ACTIVATION_RETRY_INTERVAL);
                }
                Err(error) => return Err(AppError::Activation(error)),
            },
        }
    }
}

#[cfg(windows)]
fn start_windows_listener(
    client: &Arc<AgentClient>,
    endpoint: Endpoint,
    tx: mpsc::Sender<ActivationRequest>,
) -> Result<(), std::io::Error> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    client.spawn_background(async move {
        match instance_ipc::Listener::bind(endpoint) {
            Ok(listener) => {
                if ready_tx.send(Ok(())).is_err() {
                    // 启动方已结束等待，不留下无人拥有的激活监听任务。
                    log::debug!("activation listener startup receiver closed");
                    return;
                }
                listener.listen(tx).await;
            }
            Err(error) => {
                if ready_tx.send(Err(error)).is_err() {
                    log::debug!("activation listener startup receiver closed after bind failure");
                }
            }
        }
    });
    ready_rx
        .recv_timeout(ACTIVATION_RETRY_TIMEOUT)
        .map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("activation listener did not start: {error}"),
            )
        })?
}

/// 创建 GPUI 应用。macOS 关闭 GPUI 无障碍：`accesskit_macos::SubclassingAdapter`
/// 会动态改写窗口内容视图的类，窗口关闭释放适配器时又无条件改回原类，抹掉
/// Touch Bar（`_NSTouchBarFinder`）在该视图上注册的 KVO；下一帧移除观察者抛出
/// NSException，带 Touch Bar 的 Mac 关闭任意窗口即闪退（SIGILL）。
#[cfg(target_os = "macos")]
fn desktop_application() -> gpui::Application {
    gpui::Application::new_inaccessible(gpui_platform::current_platform(false))
}

#[cfg(not(target_os = "macos"))]
fn desktop_application() -> gpui::Application {
    gpui_platform::application()
}

fn open_main_minimized(cx: &mut App) {
    crate::windows::main::open_unfocused_then(cx, |handle, cx| {
        if let Err(error) = handle.update(cx, |_, window, _| window.minimize_window()) {
            log::debug!("view or window released before lifecycle update: {error:#}");
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
enum StartupWindow {
    RevealMain,
    UnfocusedMain,
    TrayOnly,
}

fn startup_window(
    capture_batch: bool,
    plain: bool,
    spawned_agent: bool,
    snapshot: Option<&fluxdown_protocol::AgentSnapshot>,
) -> StartupWindow {
    if capture_batch {
        // Batch opens only stay quiet when silent downloads are enabled. An unfocused
        // main window remains the entry point if there is no resident tray.
        if let Some(snapshot) = snapshot
            && snapshot.preferences.values.get("download.silent_download")
                == Some(&serde_json::Value::Bool(true))
        {
            return if snapshot.shell.tray_available && snapshot.shell.resident {
                StartupWindow::TrayOnly
            } else {
                StartupWindow::UnfocusedMain
            };
        }
    } else if plain && spawned_agent && snapshot.is_some_and(launch::start_in_tray) {
        // The start-in-tray preference only applies when a plain launch started the agent.
        return StartupWindow::TrayOnly;
    }
    StartupWindow::RevealMain
}

/// 会话已就绪（拿到快照或已确认离线）立即执行，否则等到就绪后执行一次。
fn after_session_settled(cx: &mut App, run: impl FnOnce(&mut App) + 'static) {
    let session = Desktop::global(cx).session.clone();
    if session.read(cx).is_settled() {
        run(cx);
        return;
    }
    let subscription = std::rc::Rc::new(std::cell::RefCell::new(None));
    let holder = std::rc::Rc::clone(&subscription);
    let mut run = Some(run);
    *subscription.borrow_mut() = Some(cx.subscribe(&session, move |_, signal, cx| {
        if matches!(
            signal,
            SessionSignal::Snapshot(_)
                | SessionSignal::Stale
                | SessionSignal::Fatal(_)
                | SessionSignal::ServiceFailed(_)
        ) && holder.borrow_mut().take().is_some()
            && let Some(run) = run.take()
        {
            run(cx);
        }
    }));
}

/// A modern agent owns the launch. Keep its cold process alive for delivery
/// without arming the CLI ID against a snapshot that may already be completed.
fn wait_for_task_launch(task_id: String, cx: &mut App) -> oneshot::Receiver<()> {
    let (done, wait) = oneshot::channel();
    let session = Desktop::global(cx).session.clone();
    let finish = |bootstrap: TaskLaunchBootstrap,
                  task_id: String,
                  done: oneshot::Sender<()>,
                  cx: &mut App| {
        if let Some(task_id) = bootstrap.legacy_task(task_id) {
            crate::progress_windows::user_started_on_launch(task_id, cx);
        }
        if done.send(()).is_err() {
            log::trace!("task window launch wait receiver already released");
        }
    };
    let bootstrap = session.read(cx).task_launch_bootstrap();
    if bootstrap != TaskLaunchBootstrap::Waiting {
        finish(bootstrap, task_id, done, cx);
        return wait;
    }
    let subscription = std::rc::Rc::new(std::cell::RefCell::new(None));
    let holder = std::rc::Rc::clone(&subscription);
    let mut launch = Some((task_id, done));
    *subscription.borrow_mut() = Some(cx.observe(&session, move |session, cx| {
        let bootstrap = session.read(cx).task_launch_bootstrap();
        if bootstrap != TaskLaunchBootstrap::Waiting
            && let Some((task_id, done)) = launch.take()
        {
            finish(bootstrap, task_id, done, cx);
            holder.borrow_mut().take();
        }
    }));
    wait
}

/// Let pending-capture windows consume the first snapshot before a windowless quit.
/// The lifecycle also waits for active submissions and their receipts.
fn quit_when_nothing_to_confirm(cx: &mut App) {
    after_first_snapshot(cx, lifecycle::quit_ui);
}

/// 已有快照立即执行，否则等首个快照到达后执行一次。
fn after_first_snapshot(cx: &mut App, run: fn(&mut App)) {
    let session = Desktop::global(cx).session.clone();
    if session.read(cx).latest().is_some() {
        run(cx);
        return;
    }
    let subscription = std::rc::Rc::new(std::cell::RefCell::new(None));
    let holder = std::rc::Rc::clone(&subscription);
    *subscription.borrow_mut() = Some(cx.subscribe(&session, move |_, signal, cx| {
        if matches!(signal, SessionSignal::Snapshot(_)) {
            run(cx);
            holder.borrow_mut().take();
        }
    }));
}

/// 偏好 → 全局外观、活动栏与语言。唯一的投影入口：主题 / 语言等由偏好派生的全局状态只在这里
/// 修改，界面控件只写偏好（[`Desktop::set_pref`] / `SettingsStore::set_pref`）。偏好视图含本地
/// 未回执编辑，快照或无关键的事件回流都不会把刚做的改动回弹。
fn observe_preferences(cx: &mut App) {
    let store = Desktop::global(cx).settings_store.clone();
    let mut applied = BTreeMap::new();
    cx.observe(&store, move |store, cx| {
        let values = store.read(cx).preferences();
        if *values == applied {
            return;
        }
        applied.clone_from(values);
        apply_preferences(&applied, cx);
    })
    .detach();
}

fn apply_preferences(values: &BTreeMap<String, serde_json::Value>, cx: &mut App) {
    let translator = Desktop::global(cx).translator.clone();
    // 导入主题先于外观注册，`custom:<id>` 选择才能直接命中。
    for failure in fluxdown_ui_settings::sync_theme_library(values, cx) {
        log::warn!("failed to load imported theme: {failure}");
    }
    fluxdown_ui_theme::apply_appearance_preferences(values, cx);
    crate::backdrop::apply_preference(values, cx);
    fluxdown_ui_icon_pack::apply_icon_pack_preference(values, cx);
    {
        let client = Arc::clone(&Desktop::global(cx).client);
        crate::app_icon::apply_preference(values, &client, cx);
    }
    apply_activity_bar_preferences(values, cx);
    let mut refresh_windows = fluxdown_ui_components::size_units::apply(
        values
            .get(fluxdown_ui_components::size_units::PREF_KEY)
            .and_then(serde_json::Value::as_str),
    );
    if refresh_windows {
        fluxdown_ui_plugin_ui::portable::refresh_size_units(cx);
    }
    if let Some(locale) = values
        .get("general.locale")
        .and_then(serde_json::Value::as_str)
    {
        let target = if locale == "system" {
            system_locale()
        } else {
            locale.to_owned()
        };
        let locale_changed = translator.update(cx, |translator, cx| {
            let changed = translator.set_locale(&target);
            if changed {
                gpui_component::set_locale(component_locale(translator.locale()));
                cx.notify();
            }
            changed
        });
        refresh_windows |= locale_changed;
    }
    if refresh_windows {
        // Component locale and size formatting are process-wide, outside tracked render state.
        cx.refresh_windows();
    }
    // 界面语言（含跟随系统）一变，汉字主字体与回退链随之更新；未变时为空操作。
    let preference = han_font_preference(translator.read(cx));
    fluxdown_ui_theme::set_han_font_preference(preference, cx);
}

/// 界面语言 → 汉字字体偏好：中文界面按界面语言的简 / 繁；非中文界面按系统语言推导回退链
/// 里优先的字形（文件名等用户数据多与系统语言同字形），推不出时取简体。
fn han_font_preference(translator: &Translator) -> fluxdown_ui_theme::HanFontPreference {
    use fluxdown_ui_theme::{HanFontPreference, HanScript};
    if let Some(script) = HanScript::from_locale(translator.locale()) {
        return HanFontPreference {
            script,
            chinese_ui: true,
        };
    }
    let mut system = translator.clone();
    system.set_locale(&system_locale());
    HanFontPreference {
        script: HanScript::from_locale(system.locale()).unwrap_or_default(),
        chinese_ui: false,
    }
}

/// 偏好快照/事件 → 活动栏可选入口可见性与 chrome 布局（条目与偏好键见 `activity` /
/// `chrome_layout`）。
fn apply_activity_bar_preferences(values: &BTreeMap<String, serde_json::Value>, cx: &mut App) {
    let Some(shell) = Desktop::global(cx).main_shell.clone() else {
        return;
    };
    if let Err(error) = shell.update(cx, |shell, cx| {
        crate::activity::apply_visibility(shell, values, cx);
        crate::chrome_layout::apply(shell, values, cx);
        crate::menus::apply_menu_bar_visibility(shell, values, cx);
    }) {
        log::debug!("view or window released before lifecycle update: {error:#}");
    }
}

pub(crate) struct CaptureCalls<I> {
    batch: bool,
    gated: bool,
    calls: I,
}

fn take_message_captures(
    message: &mut ActivateMessage,
) -> Option<CaptureCalls<impl Iterator<Item = SystemOpenCaptureCall> + use<>>> {
    let gated = !message.files.is_empty();
    capture_calls(message.take_targets(), gated)
}

fn native_capture_calls(
    targets: Vec<String>,
) -> Option<CaptureCalls<impl Iterator<Item = SystemOpenCaptureCall>>> {
    let targets = targets
        .into_iter()
        .filter_map(launch::system_open_target)
        .collect::<Vec<_>>();
    let gated = targets
        .iter()
        .any(|target| matches!(target, SystemOpenTarget::Torrent(_)));
    capture_calls(targets, gated)
}

// Keep each item's original association and build only one RPC chunk at a time.
pub(crate) fn capture_calls(
    targets: impl IntoIterator<Item = SystemOpenTarget>,
    gated: bool,
) -> Option<CaptureCalls<impl Iterator<Item = SystemOpenCaptureCall>>> {
    let mut targets = targets.into_iter().peekable();
    targets.peek()?;
    let (batch, calls) = system_open_capture_calls(targets);
    Some(CaptureCalls {
        batch,
        gated,
        calls,
    })
}

/// Start the RPCs on the agent runtime; their owner handles the receipt on the UI thread.
pub(crate) fn submit_captures_detached(
    client: &Arc<AgentClient>,
    captures: CaptureCalls<impl Iterator<Item = SystemOpenCaptureCall> + Send + 'static>,
) -> CaptureSubmission {
    let (done, finished) = oneshot::channel();
    let worker = client.clone();
    client.spawn_background(async move {
        let failure = submit_capture_calls(captures, |method, params, gated| {
            worker.call_system_open(method, params, gated)
        })
        .await;
        if done.send(failure).is_err() {
            log::trace!("capture submission completion receiver closed");
        }
    });
    finished
}

fn capture_submission_task(submission: CaptureSubmission, cx: &App) -> gpui::Task<()> {
    cx.spawn(async move |cx| match submission.await {
        Ok(Some(failure)) => {
            // Display local failures before releasing the hold that may let the app quit.
            cx.update(|cx| crate::windows::new_download::show_capture_failure(failure, cx));
        }
        Ok(None) => {}
        Err(_) => log::debug!("capture submission completion sender released"),
    })
}

async fn submit_capture_calls<F>(
    CaptureCalls {
        batch,
        gated,
        calls,
    }: CaptureCalls<impl Iterator<Item = SystemOpenCaptureCall>>,
    mut call: impl FnMut(&'static str, serde_json::Value, bool) -> F,
) -> Option<CaptureSubmissionFailure>
where
    F: Future<Output = CaptureReply>,
{
    use fluxdown_protocol::{
        ErrorReason, RpcErrorData,
        capture_link::{
            system_open_batch_outcome_unknown, system_open_batch_unreported_not_added,
            system_open_delivery_notice, system_open_link_count, system_open_single_capture_call,
        },
    };

    let mut not_added = 0;
    let mut oversized = 0;
    let mut unknown = false;
    let mut routing_notice = None;
    let mut record = |method, count, batch_receipt, result: Result<_, RpcErrorData>| match result {
        Ok(response) => {
            if batch_receipt {
                not_added += usize::try_from(system_open_batch_unreported_not_added(&response))
                    .unwrap_or_default();
                unknown |= system_open_batch_outcome_unknown(&response);
            }
            // Batch receipts alias failedCount/uncertainCount to rejected/unknown.
            if (!batch_receipt || response.get("rejected").is_none())
                && let Some(notice) = system_open_delivery_notice(&response)
                && routing_notice != Some("captureRoutingDeliveryUncertain")
            {
                routing_notice = Some(notice);
            }
        }
        Err(error) => {
            log::warn!("failed to submit capture via {method}: {:?}", error.code);
            if capture_rpc_outcome_unknown(&error, !batch_receipt && count > 1) {
                unknown = true;
            } else {
                not_added += count;
            }
        }
    };

    for capture in calls {
        let (method, params, count) = match capture {
            Ok(call) => call,
            Err(count) => {
                oversized += count;
                continue;
            }
        };
        let result = call(method, params, gated).await;
        if !batch {
            let error = match result.into_rpc_result() {
                Ok(receipt) => {
                    return system_open_delivery_notice(&receipt).map(|notice| {
                        CaptureSubmissionFailure::Routed {
                            notice,
                            not_added: 0,
                            unknown: false,
                        }
                    });
                }
                Err(error) => error,
            };
            log::warn!("failed to submit capture via {method}: {:?}", error.code);
            return if error.reason == Some(ErrorReason::RpcReplyLost) {
                // The transport's interruption notice already covers a torrent
                // file, with its exact path and instructions to check the list.
                (method != fluxdown_protocol::method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE)
                    .then_some(CaptureSubmissionFailure::SingleUnknown)
            } else {
                Some(CaptureSubmissionFailure::Single)
            };
        }
        match result {
            CaptureReply::Rpc(result) => record(method, count, true, result),
            CaptureReply::Legacy(items) => {
                for item in items {
                    let count = item["request"]["url"]
                        .as_str()
                        .map_or(1, system_open_link_count);
                    let (method, params) = system_open_single_capture_call(item);
                    record(
                        method,
                        count,
                        false,
                        call(method, params, gated).await.into_rpc_result(),
                    );
                }
            }
        }
    }
    not_added += oversized;
    if let Some(notice) = routing_notice {
        return Some(CaptureSubmissionFailure::Routed {
            notice,
            not_added,
            unknown: unknown && notice != "captureRoutingDeliveryUncertain",
        });
    }
    match (unknown, not_added) {
        (true, not_added) => Some(CaptureSubmissionFailure::BatchUnknown { not_added }),
        (false, 0) => None,
        (false, not_added) => Some(CaptureSubmissionFailure::BatchNotAdded(not_added)),
    }
}

/// 桌面侧推导的 agent 路径；镜像 `native/agent/src/runtime.rs` 的 `resolve_agent_data_dir`。
/// 桌面端不依赖 agent crate，只解析路径；旧状态的便携迁移由 agent 独占处理。
#[derive(Debug, PartialEq, Eq)]
struct DesktopPaths {
    /// 数据根：`FLUXDOWN_DATA_DIR`，否则（Windows 便携版）`<exe>/portable_data`，否则 ProjectDirs 数据目录。
    data_root: std::path::PathBuf,
    /// `FLUXDOWN_AGENT_DATA_DIR`，否则 `<数据根>/agent`。
    agent_data_dir: std::path::PathBuf,
    /// `FLUXDOWN_AGENT_TOKEN_FILE`，否则 `<agent 数据目录>/agent.token`。
    agent_token: std::path::PathBuf,
}

impl DesktopPaths {
    fn from_env() -> Self {
        Self::resolve(
            |name| env::var_os(name),
            portable_data_dir(),
            directories::ProjectDirs::from("dev", "zerx", "FluxDown")
                .map(|project| project.data_dir().to_owned()),
        )
    }

    fn resolve(
        lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
        portable_data_dir: Option<std::path::PathBuf>,
        project_data_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let data_root = lookup("FLUXDOWN_DATA_DIR")
            .map(std::path::PathBuf::from)
            .or(portable_data_dir)
            .or(project_data_dir)
            .unwrap_or_default();
        let agent_data_dir = lookup("FLUXDOWN_AGENT_DATA_DIR")
            .map_or_else(|| data_root.join("agent"), std::path::PathBuf::from);
        let agent_token = lookup("FLUXDOWN_AGENT_TOKEN_FILE").map_or_else(
            || agent_data_dir.join("agent.token"),
            std::path::PathBuf::from,
        );
        Self {
            data_root,
            agent_data_dir,
            agent_token,
        }
    }
}

/// Windows 便携版：`<exe>/portable` 标记存在时数据在 `<exe>/portable_data`（与 agent 同判定）。
#[cfg(windows)]
fn portable_data_dir() -> Option<std::path::PathBuf> {
    portable_data_dir_for_exe(&env::current_exe().ok()?)
}

/// 标记使用 `exists()`，与 `native/agent/src/runtime.rs` 的 `portable_data_dir` 一致。
#[cfg(any(windows, test))]
fn portable_data_dir_for_exe(exe: &Path) -> Option<std::path::PathBuf> {
    let exe_dir = exe.parent()?;
    exe_dir
        .join("portable")
        .exists()
        .then(|| exe_dir.join("portable_data"))
}

#[cfg(not(windows))]
fn portable_data_dir() -> Option<std::path::PathBuf> {
    None
}

/// 桌面数据根目录（旧版导入主题文件所在，见 `legacy_themes`）。
pub(crate) fn app_data_dir() -> std::path::PathBuf {
    DesktopPaths::from_env().data_root
}

/// agent 数据目录；诊断日志写在其下 `logs/`。
pub(crate) fn agent_data_dir() -> std::path::PathBuf {
    DesktopPaths::from_env().agent_data_dir
}

/// Engine data root for host startup settings; mirrors the agent's daemon data directory.
pub(crate) fn engine_data_dir() -> std::path::PathBuf {
    use std::path::PathBuf;

    if let Some(path) = env::var_os("FLUXDOWN_DATA_DIR") {
        return PathBuf::from(path);
    }

    #[cfg(target_os = "linux")]
    {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env::var_os("HOME").unwrap_or_else(|| ".".into()))
                    .join(".local")
                    .join("share")
            })
            .join("fluxdown")
    }
    #[cfg(target_os = "macos")]
    {
        PathBuf::from(env::var_os("HOME").unwrap_or_else(|| ".".into()))
            .join("Library")
            .join("Application Support")
            .join("fluxdown")
    }
    #[cfg(target_os = "windows")]
    {
        let exe = env::current_exe().ok();
        if let Some(path) = exe.as_deref().and_then(portable_data_dir_for_exe) {
            return path;
        }
        env::var_os("LOCALAPPDATA")
            .or_else(|| env::var_os("APPDATA"))
            .map_or_else(
                || {
                    exe.as_deref()
                        .and_then(Path::parent)
                        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
                },
                |path| PathBuf::from(path).join("FluxDown"),
            )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        PathBuf::from(".")
    }
}

fn agent_token_path() -> std::path::PathBuf {
    DesktopPaths::from_env().agent_token
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queued_resume_is_applied_before_a_completion_already_in_the_channel() {
        use fluxdown_protocol::{EventFrame, TaskWindowLaunch};

        let task_status = |sequence, status| {
            let task = serde_json::from_value(serde_json::json!({
                "taskId": "resumed", "url": "https://example.test/task",
                "fileName": "task", "saveDir": "/tmp", "status": status,
                "downloadedBytes": 0, "totalBytes": 1, "createdAt": "1",
            }))
            .expect("task fixture");
            AgentClientEvent::Event(Box::new(EventFrame {
                epoch: "a".to_owned(),
                sequence,
                previous: None,
                event: ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task))),
            }))
        };
        let status = |event: &AgentClientEvent| {
            let AgentClientEvent::Event(frame) = event else {
                panic!("expected task projection");
            };
            let ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task))) =
                &frame.event
            else {
                panic!("expected task status");
            };
            task.status
        };
        for recovered in [false, true] {
            let (sender, mut events) = mpsc::channel(3);
            let launches = vec![TaskWindowLaunch::Resumed("resumed".to_owned())];
            sender.send(task_status(1, 1)).await.expect("active row");
            sender
                .send(if recovered {
                    AgentClientEvent::CaptureLaunches(launches)
                } else {
                    AgentClientEvent::UiReady(launches)
                })
                .await
                .expect("resume delivery");
            sender
                .send(task_status(2, 3))
                .await
                .expect("completion row");
            drop(sender);

            let first = next_agent_batch(&mut events).await.expect("resume batch");
            let [active, launch] = first.as_slice() else {
                panic!("completion must not reach the projection in the resume update");
            };
            assert_eq!(status(active), 1);
            assert!(matches!(
                launch,
                AgentClientEvent::UiReady(_) | AgentClientEvent::CaptureLaunches(_)
            ));
            let tail = next_agent_batch(&mut events)
                .await
                .expect("completion batch");
            let [completed] = tail.as_slice() else {
                panic!("completion must follow the resume update");
            };
            assert_eq!(status(completed), 3);
        }
    }

    fn test_dir(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("fluxdown-app-{label}-{}", std::process::id()))
    }

    fn silent_startup_snapshot() -> fluxdown_protocol::AgentSnapshot {
        let mut snapshot = fluxdown_protocol::AgentSnapshot::default();
        snapshot.shell.tray_available = true;
        snapshot.shell.resident = true;
        snapshot
            .preferences
            .values
            .insert("download.silent_download".to_owned(), true.into());
        snapshot
    }

    #[test]
    fn finder_multi_open_reuses_quiet_startup_policy_without_argv() {
        let launch = LaunchOptions::from_args([]);
        let dir = test_dir("finder-multi-open");
        std::fs::create_dir_all(&dir).unwrap();
        let files = vec![dir.join("one.torrent"), dir.join("two.torrent")];
        let mut targets = vec!["file:///ignored.txt".to_owned()];
        for file in &files {
            std::fs::write(file, []).unwrap();
            targets.push(format!("file://{}", file.display()));
        }
        let mut captures = native_capture_calls(targets).expect("Finder capture");
        std::fs::remove_dir_all(dir).unwrap();
        let (_, params, _) = captures
            .calls
            .next()
            .expect("Finder batch")
            .expect("valid batch");
        assert_eq!(
            params["items"],
            serde_json::json!(
                files
                    .iter()
                    .map(|file| serde_json::json!({"path": file, "association": "torrent"}))
                    .collect::<Vec<_>>()
            ),
        );

        let mut snapshot = silent_startup_snapshot();
        let decide = |snapshot: &fluxdown_protocol::AgentSnapshot| {
            startup_window(captures.batch, launch.is_plain(), false, Some(snapshot))
        };
        assert_eq!(decide(&snapshot), StartupWindow::TrayOnly);
        snapshot.shell.tray_available = false;
        assert_eq!(decide(&snapshot), StartupWindow::UnfocusedMain);
        snapshot.shell.tray_available = true;
        snapshot.shell.resident = false;
        assert_eq!(decide(&snapshot), StartupWindow::UnfocusedMain);
        snapshot
            .preferences
            .values
            .remove("download.silent_download");
        assert_eq!(decide(&snapshot), StartupWindow::RevealMain);
    }

    const TWO_LINKS: &str =
        "fluxdown://download/?url=%20https://example.test/a%20%0D%0A%20%0Ahttps://example.test/b";
    const ONE_LINK: &str = "fluxdown://download/?url=https://example.test/a%0D%0A%20%0A";

    #[test]
    fn deep_link_startup_classifies_expanded_argv_and_native_opens() {
        let snapshot = silent_startup_snapshot();
        for (link, expected) in [
            (TWO_LINKS, StartupWindow::TrayOnly),
            (ONE_LINK, StartupWindow::RevealMain),
        ] {
            let mut launch = LaunchOptions::from_args([link.to_owned()]);
            let plain = launch.is_plain();
            let mut message = take_launch_activation(&mut launch);
            let argv = take_message_captures(&mut message).expect("argument capture");
            assert_eq!(
                startup_window(argv.batch, plain, false, Some(&snapshot)),
                expected,
            );

            let native = native_capture_calls(vec![link.to_owned()]).expect("native capture");
            assert_eq!(
                startup_window(native.batch, true, false, Some(&snapshot)),
                expected,
            );
        }
    }

    #[test]
    fn deep_link_forwarding_reveals_only_for_single_or_explicit_activation() {
        for (link, explicit, expected) in [
            (TWO_LINKS, false, false),
            (ONE_LINK, false, true),
            (TWO_LINKS, true, true),
        ] {
            let args = std::iter::once(link.to_owned())
                .chain(explicit.then(|| "--activate-existing".to_owned()));
            let mut message = take_launch_activation(&mut LaunchOptions::from_args(args));
            let captures = take_message_captures(&mut message).expect("forwarded capture");
            assert_eq!(message.reveals_main(captures.batch), expected);
        }
    }

    #[test]
    fn plain_startup_reveals_unless_it_started_an_agent_with_tray_preference() {
        let mut snapshot = fluxdown_protocol::AgentSnapshot::default();
        snapshot.shell.tray_available = true;
        snapshot.shell.resident = true;
        snapshot
            .preferences
            .values
            .insert("start_minimized_to_tray".to_owned(), true.into());
        assert_eq!(
            startup_window(false, true, false, Some(&snapshot)),
            StartupWindow::RevealMain
        );
        assert_eq!(
            startup_window(false, true, true, Some(&snapshot)),
            StartupWindow::TrayOnly
        );
        assert_eq!(
            startup_window(false, true, true, None),
            StartupWindow::RevealMain
        );
    }

    #[test]
    fn mixed_system_open_preserves_native_argv_and_forwarded_order() {
        use fluxdown_protocol::capture_link::OpenAssociation;
        use fluxdown_protocol::method::{AGENT_CAPTURE_SUBMIT, AGENT_CAPTURE_SUBMIT_TORRENT_FILE};
        use serde_json::json;

        let dir = test_dir("mixed-system-open");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("two.torrent");
        std::fs::write(&file, []).unwrap();
        let args = [
            "fluxdown://download?url=magnet%3A%3Fxt%3Dabc&filename=one".to_owned(),
            file.display().to_string(),
            "magnet:?xt=def".to_owned(),
        ];
        let native = native_capture_calls(args.to_vec()).expect("native capture");
        let mut primary = take_launch_activation(&mut LaunchOptions::from_args(args));
        let mut forwarded: ActivateMessage =
            serde_json::from_str(&serde_json::to_string(&primary).unwrap()).unwrap();
        let argv = take_message_captures(&mut primary).expect("argv capture");
        let forwarded = take_message_captures(&mut forwarded).expect("forwarded capture");
        std::fs::remove_dir_all(dir).unwrap();

        fn mixed_params(
            mut capture: CaptureCalls<impl Iterator<Item = SystemOpenCaptureCall>>,
        ) -> serde_json::Value {
            assert!(capture.batch);
            let (method, params, _) = capture
                .calls
                .next()
                .expect("mixed batch")
                .expect("valid batch");
            assert_eq!(method, AGENT_CAPTURE_SUBMIT);
            assert!(capture.calls.next().is_none());
            params
        }
        let expected = json!({
            "silent": true,
            "items": [
                {
                    "request": {"url": "magnet:?xt=abc", "filename": "one"},
                    "association": null,
                    "contextUnknown": true,
                },
                {"path": file.display().to_string(), "association": OpenAssociation::Torrent},
                {
                    "request": {"url": "magnet:?xt=def", "filename": ""},
                    "association": OpenAssociation::Magnet,
                    "contextUnknown": false,
                },
            ],
        });
        assert_eq!(mixed_params(native), expected);
        assert_eq!(mixed_params(argv), expected);
        assert_eq!(mixed_params(forwarded), expected);

        let CaptureCalls {
            batch, mut calls, ..
        } = capture_calls([SystemOpenTarget::Torrent(file.clone())], true)
            .expect("torrent capture");
        let (method, params, _) = calls
            .next()
            .expect("single torrent")
            .expect("valid torrent");
        assert!(!batch);
        assert_eq!(method, AGENT_CAPTURE_SUBMIT_TORRENT_FILE);
        assert_eq!(
            params,
            json!({
                "silent": true,
                "path": file.display().to_string(),
                "association": OpenAssociation::Torrent,
            }),
        );
    }

    #[test]
    fn system_open_keeps_all_sources_at_and_above_batch_limit() {
        use fluxdown_protocol::{capture_link::OpenAssociation, method::AGENT_CAPTURE_SUBMIT};
        use serde_json::json;

        for (total, expected_sizes) in [(1_000, [1_000].as_slice()), (1_001, [1_000, 1].as_slice())]
        {
            let urls = (0..total - 1)
                .map(|id| format!("magnet:?xt=urn:btih:{id}"))
                .collect::<Vec<_>>();
            let targets = urls
                .iter()
                .cloned()
                .map(SystemOpenTarget::Link)
                .chain([SystemOpenTarget::Torrent("/tmp/last.torrent".into())]);
            let CaptureCalls { batch, calls, .. } = capture_calls(targets, true).expect("capture");
            assert!(batch);
            let calls = calls.collect::<Result<Vec<_>, _>>().expect("valid batches");
            let chunks = calls
                .iter()
                .map(|(method, params, _)| {
                    assert_eq!(*method, AGENT_CAPTURE_SUBMIT);
                    assert_eq!(params["silent"], true);
                    params["items"].as_array().expect("batch items")
                })
                .collect::<Vec<_>>();
            assert_eq!(
                chunks.iter().map(|chunk| chunk.len()).collect::<Vec<_>>(),
                expected_sizes,
            );
            let mut items = chunks.into_iter().flatten();
            for url in urls {
                assert_eq!(
                    items.next(),
                    Some(&json!({
                        "request": { "url": url, "filename": "" },
                        "association": OpenAssociation::Magnet,
                        "contextUnknown": false,
                    })),
                );
            }
            assert_eq!(
                items.next(),
                Some(&json!({
                    "path": "/tmp/last.torrent",
                    "association": OpenAssociation::Torrent,
                })),
            );
            assert!(items.next().is_none());
        }
    }

    #[test]
    fn system_open_keeps_an_admissible_wrapper_intact() {
        use fluxdown_protocol::{
            capture_link::{SYSTEM_OPEN_BATCH_LIMIT, batch_urls},
            method::AGENT_CAPTURE_SUBMIT,
        };

        let limit = SYSTEM_OPEN_BATCH_LIMIT;
        let encoded_urls = (0..limit)
            .map(|id| format!("%20https://example.test/{id}%20%0D%0A%20%0A"))
            .collect::<String>();
        let wrapper = format!("fluxdown://download?url={encoded_urls}&filename=not-for-every-link");
        let CaptureCalls {
            batch, mut calls, ..
        } = capture_calls([SystemOpenTarget::Link(wrapper)], false).expect("wrapper capture");
        assert!(batch);

        let (method, params, count) = calls.next().expect("wrapper").expect("admissible");
        assert_eq!(method, AGENT_CAPTURE_SUBMIT);
        assert_eq!(count, limit);
        let [item] = params["items"].as_array().expect("batch items").as_slice() else {
            panic!("a wrapper must be one admission unit");
        };
        assert_eq!(item["request"]["filename"], "");
        assert!(
            batch_urls(item["request"]["url"].as_str().unwrap())
                .eq((0..limit).map(|id| format!("https://example.test/{id}")))
        );
        assert!(calls.next().is_none());
    }

    #[tokio::test]
    async fn system_open_rejects_oversized_wrappers_without_losing_other_targets() {
        use fluxdown_protocol::{
            capture_link::SYSTEM_OPEN_BATCH_LIMIT, method::AGENT_CAPTURE_SUBMIT,
        };
        use serde_json::json;

        let count = SYSTEM_OPEN_BATCH_LIMIT + 1;
        let wrapper = format!(
            "fluxdown://download?url={}",
            "https://example.test/oversized%0A".repeat(count)
        );
        let captures = capture_calls(
            [
                SystemOpenTarget::Link(wrapper),
                SystemOpenTarget::Torrent("/tmp/last.torrent".into()),
            ],
            true,
        )
        .expect("capture");
        let mut dispatched = 0;
        let failure = submit_capture_calls(captures, |method, params, _| {
            dispatched += 1;
            assert_eq!(method, AGENT_CAPTURE_SUBMIT);
            assert_eq!(
                params["items"],
                json!([{"path": "/tmp/last.torrent", "association": "torrent"}]),
            );
            std::future::ready(CaptureReply::Rpc(Ok(json!({"taskIds": ["torrent"]}))))
        })
        .await;
        assert_eq!(dispatched, 1);
        assert_eq!(
            failure,
            Some(CaptureSubmissionFailure::BatchNotAdded(count))
        );
    }

    #[tokio::test]
    async fn system_open_legacy_mixed_batch_keeps_routing_notice_and_local_failure_count() {
        use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData, method};
        use serde_json::json;

        let captures = capture_calls(
            [
                SystemOpenTarget::Link("https://example.test/routed".into()),
                SystemOpenTarget::Torrent("/tmp/release.torrent".into()),
            ],
            true,
        )
        .expect("mixed capture");
        let mut attempts = 0;
        let failure = submit_capture_calls(captures, |method, mut params, _| {
            attempts += 1;
            let reply = match attempts {
                1 => {
                    assert_eq!(method, method::AGENT_CAPTURE_SUBMIT);
                    let serde_json::Value::Array(items) = params["items"].take() else {
                        panic!("expected a batch before falling back to single requests");
                    };
                    CaptureReply::Legacy(items)
                }
                2 => {
                    assert_eq!(method, method::AGENT_CAPTURE_SUBMIT);
                    CaptureReply::Rpc(Ok(json!({"uncertainCount": 1})))
                }
                3 => {
                    assert_eq!(method, method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE);
                    CaptureReply::Rpc(Err(RpcErrorData::new(
                        ApplicationErrorCode::NotFound,
                        false,
                    )))
                }
                _ => panic!("system-open retried an item"),
            };
            std::future::ready(reply)
        })
        .await;
        assert_eq!(
            failure,
            Some(CaptureSubmissionFailure::Routed {
                notice: "captureRoutingDeliveryUncertain",
                not_added: 1,
                unknown: false,
            })
        );
    }

    #[tokio::test]
    async fn system_open_single_torrent_lost_reply_uses_only_the_interruption_notice() {
        use fluxdown_protocol::{ApplicationErrorCode, ErrorReason, RpcErrorData};

        for (reason, expected) in [
            (None, Some(CaptureSubmissionFailure::Single)),
            (Some(ErrorReason::RpcReplyLost), None),
        ] {
            let capture = capture_calls(
                [SystemOpenTarget::Torrent("/tmp/release.torrent".into())],
                true,
            )
            .expect("single torrent capture");
            let failure = submit_capture_calls(capture, |_, _, _| {
                let mut error = RpcErrorData::new(ApplicationErrorCode::Unavailable, true);
                error.reason = reason;
                std::future::ready(CaptureReply::Rpc(Err(error)))
            })
            .await;
            assert_eq!(failure, expected);
        }
    }

    #[tokio::test]
    async fn system_open_counts_expanded_failures_without_replaying_a_chunk() {
        use fluxdown_protocol::{
            ApplicationErrorCode, ErrorReason, RpcErrorData, capture_link::batch_urls,
        };
        use serde_json::json;

        let wrapper = |range: std::ops::Range<usize>| {
            let lines = range
                .map(|id| format!("https://example.test/{id}%0A"))
                .collect::<String>();
            format!("fluxdown://download?url={lines}")
        };
        let targets = [
            SystemOpenTarget::Link(wrapper(0..600)),
            SystemOpenTarget::Link(wrapper(600..1_200)),
            SystemOpenTarget::Torrent("/tmp/last.torrent".into()),
        ];
        let mut submitted = 0;
        let mut attempts = 0;
        let captures = capture_calls(targets, true).expect("capture");
        let failure = submit_capture_calls(captures, |_, params, _| {
            let items = params["items"].as_array().expect("batch items");
            assert_eq!(items.len(), [1, 2][attempts]);
            for item in items {
                if let Some(urls) = item["request"]["url"].as_str() {
                    for url in batch_urls(urls) {
                        assert_eq!(url, format!("https://example.test/{submitted}"));
                        submitted += 1;
                    }
                } else {
                    assert_eq!(submitted, 1_200);
                    assert_eq!(
                        item,
                        &json!({ "path": "/tmp/last.torrent", "association": "torrent" })
                    );
                    submitted += 1;
                }
            }
            let mut error = RpcErrorData::new(ApplicationErrorCode::Unavailable, true);
            if attempts == 0 {
                error = error.with_reason(ErrorReason::RpcReplyLost);
            }
            attempts += 1;
            std::future::ready(CaptureReply::Rpc(Err(error)))
        })
        .await;
        assert_eq!(submitted, 1_201);
        assert_eq!(
            failure,
            Some(CaptureSubmissionFailure::BatchUnknown { not_added: 601 }),
        );
    }

    #[tokio::test]
    async fn system_open_legacy_keeps_partial_wrapper_outcomes_unknown() {
        use fluxdown_protocol::{
            ApplicationErrorCode, ErrorReason, RpcErrorData,
            capture_link::batch_urls,
            method::{AGENT_CAPTURE_SUBMIT, AGENT_CAPTURE_SUBMIT_TORRENT_FILE},
        };
        use serde_json::Value;

        let wrapper =
            "fluxdown://download?url=https://example.test/first%0Ahttps://example.test/second";
        for not_submitted in [false, true] {
            let mut calls = Vec::new();
            let mut added = Vec::new();
            let captures = capture_calls(
                [
                    SystemOpenTarget::Link(wrapper.to_owned()),
                    SystemOpenTarget::Torrent("/tmp/last.torrent".into()),
                ],
                true,
            )
            .expect("capture");
            let failure = submit_capture_calls(captures, |method, mut params, gated| {
                assert!(gated);
                let reply =
                    if let Some(Value::Array(items)) = params.get_mut("items").map(Value::take) {
                        assert!(calls.is_empty(), "no batch replay after legacy dispatch");
                        CaptureReply::Legacy(items)
                    } else {
                        assert_eq!(params["silent"], true);
                        let error = if method == AGENT_CAPTURE_SUBMIT_TORRENT_FILE {
                            RpcErrorData::new(ApplicationErrorCode::NotFound, false)
                        } else if not_submitted {
                            RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                                .with_reason(ErrorReason::RpcRequestNotSubmitted)
                        } else {
                            let mut urls = batch_urls(params["request"]["url"].as_str().unwrap());
                            added.push(urls.next().unwrap().to_owned());
                            assert_eq!(urls.next(), Some("https://example.test/second"));
                            RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                        };
                        calls.push((method, params));
                        CaptureReply::Rpc(Err(error))
                    };
                std::future::ready(reply)
            })
            .await;

            assert_eq!(
                calls
                    .iter()
                    .map(|(method, params)| {
                        (
                            *method,
                            params["request"]["url"]
                                .as_str()
                                .or_else(|| params["path"].as_str()),
                        )
                    })
                    .collect::<Vec<_>>(),
                vec![
                    (
                        AGENT_CAPTURE_SUBMIT,
                        Some("https://example.test/first\nhttps://example.test/second"),
                    ),
                    (AGENT_CAPTURE_SUBMIT_TORRENT_FILE, Some("/tmp/last.torrent")),
                ],
            );
            if not_submitted {
                assert!(added.is_empty());
                assert_eq!(failure, Some(CaptureSubmissionFailure::BatchNotAdded(3)));
            } else {
                assert_eq!(added, ["https://example.test/first"]);
                assert_eq!(
                    failure,
                    Some(CaptureSubmissionFailure::BatchUnknown { not_added: 1 }),
                );
            }
        }
    }

    #[tokio::test]
    async fn system_open_aggregates_receipts_even_after_unknown_chunk() {
        use fluxdown_protocol::{ApplicationErrorCode, ErrorReason, RpcErrorData};
        use serde_json::json;

        for (middle, expected) in [
            (
                Ok(json!({ "rejected": 4, "quiet": true })),
                CaptureSubmissionFailure::BatchNotAdded(3),
            ),
            (
                Ok(json!({
                    "unknown": 2, "rejected": 4, "unreportedRejected": 1,
                    "unattempted": 5, "unreportedUnattempted": 3,
                })),
                CaptureSubmissionFailure::BatchUnknown { not_added: 7 },
            ),
            (
                Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                    .with_reason(ErrorReason::RpcReplyLost)),
                CaptureSubmissionFailure::BatchUnknown { not_added: 3 },
            ),
            (
                Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true)),
                CaptureSubmissionFailure::BatchNotAdded(1_003),
            ),
        ] {
            let targets =
                (0..2_001).map(|id| SystemOpenTarget::Link(format!("https://example.test/{id}")));
            let mut replies = [
                Ok(json!({ "rejected": 2, "unreportedRejected": 1 })),
                middle,
                Ok(json!({ "rejected": 2 })),
            ]
            .into_iter();
            let captures = capture_calls(targets, false).expect("capture");
            let failure = submit_capture_calls(captures, |_, _, _| {
                std::future::ready(CaptureReply::Rpc(
                    replies.next().expect("three batch submissions"),
                ))
            })
            .await;
            assert!(replies.next().is_none());
            assert_eq!(failure, Some(expected));
        }
    }

    #[tokio::test]
    async fn system_open_unknown_receipt_includes_oversized_wrappers() {
        use fluxdown_protocol::capture_link::SYSTEM_OPEN_BATCH_LIMIT;
        use serde_json::json;

        let oversized = SYSTEM_OPEN_BATCH_LIMIT + 1;
        let wrapper = format!(
            "fluxdown://download?url={}",
            "https://example.test/oversized%0A".repeat(oversized),
        );
        let captures = capture_calls(
            [
                SystemOpenTarget::Link("https://example.test/live".into()),
                SystemOpenTarget::Link(wrapper),
            ],
            false,
        )
        .expect("capture");
        let failure = submit_capture_calls(captures, |_, params, _| {
            assert_eq!(params["items"].as_array().unwrap().len(), 1);
            std::future::ready(CaptureReply::Rpc(Ok(json!({"unknown": 1}))))
        })
        .await;
        assert_eq!(
            failure,
            Some(CaptureSubmissionFailure::BatchUnknown {
                not_added: oversized
            }),
        );
    }

    #[test]
    fn paths_follow_the_agent_resolution_rules() {
        use std::path::PathBuf;

        let project = Some(PathBuf::from("/project"));
        let resolve = |vars: &[(&str, &str)]| {
            let vars: Vec<(String, String)> = vars
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            DesktopPaths::resolve(
                |name| {
                    vars.iter()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.into())
                },
                None,
                project.clone(),
            )
        };

        let defaults = resolve(&[]);
        assert_eq!(
            defaults.agent_token,
            PathBuf::from("/project/agent/agent.token")
        );

        // 只设数据根：token 必须跟着 agent 落到 `<root>/agent`（曾经仍读 ProjectDirs）。
        let rooted = resolve(&[("FLUXDOWN_DATA_DIR", "/root")]);
        assert_eq!(rooted.data_root, PathBuf::from("/root"));
        assert_eq!(rooted.agent_data_dir, PathBuf::from("/root/agent"));
        assert_eq!(rooted.agent_token, PathBuf::from("/root/agent/agent.token"));

        let agent_dir = resolve(&[
            ("FLUXDOWN_DATA_DIR", "/root"),
            ("FLUXDOWN_AGENT_DATA_DIR", "/agent-state"),
        ]);
        assert_eq!(agent_dir.data_root, PathBuf::from("/root"));
        assert_eq!(
            agent_dir.agent_token,
            PathBuf::from("/agent-state/agent.token")
        );

        let token_file = resolve(&[
            ("FLUXDOWN_AGENT_DATA_DIR", "/agent-state"),
            ("FLUXDOWN_AGENT_TOKEN_FILE", "/secrets/token"),
        ]);
        assert_eq!(token_file.agent_data_dir, PathBuf::from("/agent-state"));
        assert_eq!(token_file.agent_token, PathBuf::from("/secrets/token"));
    }

    #[test]
    fn portable_data_precedes_project_dirs_but_not_env() {
        use std::path::PathBuf;

        let portable = Some(PathBuf::from("/exe/portable_data"));
        let project = Some(PathBuf::from("/project"));
        let paths = DesktopPaths::resolve(|_| None, portable.clone(), project.clone());
        assert_eq!(
            paths.agent_data_dir,
            PathBuf::from("/exe/portable_data/agent")
        );
        assert_eq!(
            paths.agent_token,
            PathBuf::from("/exe/portable_data/agent/agent.token")
        );
        let env_root = DesktopPaths::resolve(
            |name| (name == "FLUXDOWN_DATA_DIR").then(|| "/root".into()),
            portable.clone(),
            project.clone(),
        );
        assert_eq!(env_root.agent_data_dir, PathBuf::from("/root/agent"));
        assert_eq!(
            env_root.agent_token,
            PathBuf::from("/root/agent/agent.token")
        );

        let env_agent = DesktopPaths::resolve(
            |name| (name == "FLUXDOWN_AGENT_DATA_DIR").then(|| "/agent-state".into()),
            portable.clone(),
            project.clone(),
        );
        assert_eq!(env_agent.data_root, PathBuf::from("/exe/portable_data"));
        assert_eq!(env_agent.agent_data_dir, PathBuf::from("/agent-state"));
        assert_eq!(
            env_agent.agent_token,
            PathBuf::from("/agent-state/agent.token")
        );

        let env_all = DesktopPaths::resolve(
            |name| match name {
                "FLUXDOWN_DATA_DIR" => Some("/root".into()),
                "FLUXDOWN_AGENT_DATA_DIR" => Some("/agent-state".into()),
                "FLUXDOWN_AGENT_TOKEN_FILE" => Some("/secrets/token".into()),
                _ => None,
            },
            portable,
            project,
        );
        assert_eq!(env_all.data_root, PathBuf::from("/root"));
        assert_eq!(env_all.agent_data_dir, PathBuf::from("/agent-state"));
        assert_eq!(env_all.agent_token, PathBuf::from("/secrets/token"));
    }

    #[test]
    fn missing_portable_marker_keeps_project_paths() {
        let dir = test_dir("no-portable-marker");
        let portable = dir.join("portable_data");
        std::fs::create_dir_all(&portable).expect("create unmarked portable data directory");
        let project = dir.join("project");
        let paths = DesktopPaths::resolve(
            |_| None,
            portable_data_dir_for_exe(&dir.join("FluxDown.exe")),
            Some(project.clone()),
        );
        assert_eq!(paths.data_root, project);
        assert_eq!(paths.agent_data_dir, project.join("agent"));
        assert_eq!(paths.agent_token, project.join("agent/agent.token"));
        std::fs::remove_dir_all(dir).expect("remove unmarked fixture");
    }

    #[test]
    fn portable_marker_selects_agent_paths_for_files_and_directories() {
        let dir = test_dir("portable-marker");
        let agent_dir = dir.join("portable_data/agent");
        std::fs::create_dir_all(&agent_dir).expect("create portable agent directory");
        std::fs::write(agent_dir.join("agent.token"), "portable-token")
            .expect("write portable agent token");
        let marker = dir.join("portable");
        for directory_marker in [false, true] {
            if directory_marker {
                std::fs::create_dir(&marker).expect("create directory marker");
            } else {
                std::fs::write(&marker, "").expect("create file marker");
            }
            let paths = DesktopPaths::resolve(
                |_| None,
                portable_data_dir_for_exe(&dir.join("FluxDown.exe")),
                Some(dir.join("project")),
            );
            assert_eq!(paths.data_root, dir.join("portable_data"));
            assert_eq!(paths.agent_data_dir, agent_dir);
            assert_eq!(paths.agent_token, agent_dir.join("agent.token"));
            assert_eq!(
                std::fs::read_to_string(&paths.agent_token).expect("read portable agent token"),
                "portable-token"
            );
            if directory_marker {
                std::fs::remove_dir(&marker).expect("remove directory marker");
            } else {
                std::fs::remove_file(&marker).expect("remove file marker");
            }
        }
        std::fs::remove_dir_all(dir).expect("remove portable fixture");
    }

    #[test]
    fn activate_existing_never_claims_a_free_lock() {
        let dir = test_dir("activate-only");
        let endpoint = Endpoint::for_instance_dir(&dir);
        let outcome = acquire_or_activate(&dir, &endpoint, &ActivateMessage::default(), true, None)
            .expect("coordinate launch");
        assert!(matches!(outcome, LaunchDisposition::NoPrimary));
        if let Err(error) = std::fs::remove_dir_all(dir) {
            log::warn!("could not remove activate-only test fixture: {error}");
        }
    }

    #[test]
    fn retries_and_claims_lock_after_previous_primary_exits() {
        let dir = test_dir("takeover");
        let endpoint = Endpoint::for_instance_dir(&dir);
        let held = launch::InstanceLock::try_acquire(&dir)
            .expect("acquire initial lock")
            .expect("initial primary");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            drop(held);
        });
        let outcome =
            acquire_or_activate(&dir, &endpoint, &ActivateMessage::default(), false, None)
                .expect("take over after release");
        releaser.join().expect("release thread");
        match outcome {
            LaunchDisposition::Primary(lock) => drop(lock),
            LaunchDisposition::Activated | LaunchDisposition::NoPrimary => {
                panic!("expected primary takeover")
            }
        }
        if let Err(error) = std::fs::remove_dir_all(dir) {
            log::warn!("could not remove takeover test fixture: {error}");
        }
    }

    #[test]
    fn after_update_waits_for_the_old_primary_instead_of_forwarding() {
        let dir = test_dir("after-update");
        let endpoint = Endpoint::for_instance_dir(&dir);
        let held = launch::InstanceLock::try_acquire(&dir)
            .expect("acquire initial lock")
            .expect("initial primary");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        // 旧主实例没有激活监听：若转发则会以 Activation 错误失败。
        let outcome = acquire_or_activate(
            &dir,
            &endpoint,
            &ActivateMessage::default(),
            false,
            Some(Duration::from_secs(10)),
        )
        .expect("wait for old primary");
        releaser.join().expect("release thread");
        match outcome {
            LaunchDisposition::Primary(lock) => drop(lock),
            LaunchDisposition::Activated | LaunchDisposition::NoPrimary => {
                panic!("expected primary after waiting")
            }
        }
        if let Err(error) = std::fs::remove_dir_all(dir) {
            log::warn!("could not remove after-update test fixture: {error}");
        }
    }
}
