//! 主窗口:shell + 下载页 + RSS 页 + 离线下载页 + 推送通知页 + 右侧 AI 助手面板;关闭策略与边界持久化。

use std::{rc::Rc, sync::Arc};

use fluxdown_ui_account::AccountRailButton;
use fluxdown_ui_assistant::{AssistantHost, AssistantView};
use fluxdown_ui_components::FluxIcon;
use fluxdown_ui_downloads::{DownloadHostActions, DownloadView};
use fluxdown_ui_offline::{OfflineHost, OfflineView};
use fluxdown_ui_rss::RssView;
use fluxdown_ui_settings::{PushHost, PushView, VersionButton, VersionHost};
use fluxdown_ui_shell::{
    ChromeEditingChanged, ShellAction, ShellChrome, ShellRoute, ShellSidePanel, ShellView,
    main_window_options,
};
use gpui::{App, AppContext as _, Entity, Render, Window, WindowHandle, px, size};
use gpui_component::{Icon, Root};

use crate::{
    activity::{self, ActivityEntry},
    app::Desktop,
    capability_ports::{AgentAssistantPort, AgentOfflinePort, AgentRssPort},
    downloads_port::AgentDownloadsPort,
    onboarding::MainView,
    session::attach,
    windows::{RememberedWindow, WindowKey, WindowRegistry, bring_to_front, confirm_active_tasks},
};

pub(super) const MAIN_WINDOW_SIZE: gpui::Size<gpui::Pixels> = size(px(1120.), px(760.));

/// 显示 / 恢复 / 聚焦主窗口；窗口已关闭时重建。
pub fn reveal(cx: &mut App) {
    if let Some(handle) = WindowRegistry::handle(cx, &WindowKey::Main) {
        // A reveal can originate from the main window's own action dispatch.
        cx.defer(move |cx| {
            if let Err(error) = handle.update(cx, |_, window, cx| bring_to_front(window, cx)) {
                log::debug!("main window closed before reveal: {error:#}");
            }
        });
    } else {
        open(cx);
        cx.activate(true);
    }
}

pub(crate) fn reveal_failed_downloads(cx: &mut App) {
    crate::command_palette::navigate_now(cx, crate::activity::DOWNLOADS_ROUTE);
    let Some(downloads) = Desktop::global(cx)
        .main_downloads
        .as_ref()
        .and_then(gpui::WeakEntity::upgrade)
    else {
        return;
    };
    let Some(main) = WindowRegistry::handle(cx, &WindowKey::Main) else {
        return;
    };
    if let Err(error) = main.update(cx, |_, window, cx| {
        downloads.update(cx, |downloads, cx| {
            downloads.show_failed_downloads(window, cx)
        });
    }) {
        log::debug!("main window closed before navigating to failed downloads: {error:#}");
    }
}

/// 打开或聚焦主窗口。
pub fn open(cx: &mut App) {
    open_with(cx, true, |_, _| {});
}

/// Create an unfocused main window if it is absent, even when an auxiliary window is open.
pub fn open_unfocused(cx: &mut App) {
    open_with(cx, false, |_, _| {});
}

/// [`open_unfocused`], then run `on_opened` once a newly created main window exists.
pub fn open_unfocused_then(
    cx: &mut App,
    on_opened: impl FnOnce(WindowHandle<Root>, &mut App) + 'static,
) {
    open_with(cx, false, on_opened);
}

/// 返回是否新开了主窗口（已开 / 正在打开时为 `false`）。
pub(super) fn open_main_window<V: Render>(
    cx: &mut App,
    focus: bool,
    configure: impl FnOnce(&mut gpui::WindowOptions, &App),
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    on_opened: impl FnOnce(WindowHandle<V>, &mut App) + 'static,
) -> bool {
    if !focus && WindowRegistry::is_open(cx, &WindowKey::Main) {
        return false;
    }
    let mut options = main_window_options();
    options.focus = focus;
    configure(&mut options, cx);
    WindowRegistry::open_or_focus_then(cx, WindowKey::Main, options, build, on_opened)
}

fn open_with(
    cx: &mut App,
    focus: bool,
    on_opened: impl FnOnce(WindowHandle<Root>, &mut App) + 'static,
) {
    open_main_window(
        cx,
        focus,
        |options, cx| {
            WindowRegistry::restore_bounds(RememberedWindow::Main, options, MAIN_WINDOW_SIZE, cx);
        },
        |window, cx| {
            let desktop = Desktop::global(cx);
            let translator = desktop.translator.clone();
            let session = desktop.session.clone();
            let client = desktop.client.clone();
            let settings_store = desktop.settings_store.clone();
            fluxdown_ui_theme::show_backdrop_image(window, cx);
            let downloads_port = Arc::new(AgentDownloadsPort::new(client.clone()));
            let downloads =
                cx.new(|cx| DownloadView::new(translator.clone(), downloads_port, window, cx));
            watch_import_suspension(&client, &downloads, cx);
            let rss_port = Arc::new(AgentRssPort::new(client.clone()));
            let rss = cx.new(|cx| RssView::new(translator.clone(), rss_port, window, cx));
            #[cfg(target_os = "macos")]
            cx.subscribe(&rss, |_, event: &fluxdown_ui_rss::RssDiagnosis, cx| {
                crate::windows::settings::reveal_rss_diagnosis(cx, event);
            })
            .detach();
            let assistant_port = Arc::new(AgentAssistantPort::new(client.clone()));
            let assistant = cx.new(|cx| {
                AssistantView::new(
                    translator.clone(),
                    assistant_port,
                    AssistantHost {
                        open_account: Rc::new(|_, cx| activity::open_account(cx)),
                        open_plan_purchase: Rc::new(crate::account_host::open_plan_purchase_dialog),
                    },
                    window,
                    cx,
                )
            });
            let offline_port = Arc::new(AgentOfflinePort::new(client.clone()));
            let offline = cx.new(|cx| {
                let visible = Desktop::global(cx).offline_supported;
                let mut view = OfflineView::new(
                    translator.clone(),
                    offline_port,
                    OfflineHost {
                        open_account: Rc::new(|_, cx| activity::open_account(cx)),
                        open_plan_purchase: Rc::new(crate::account_host::open_plan_purchase_dialog),
                        open_downloads: Rc::new(|_, cx| {
                            crate::command_palette::navigate(cx, activity::DOWNLOADS_ROUTE);
                        }),
                        open_offline: Rc::new(|_, cx| {
                            crate::command_palette::navigate(cx, activity::OFFLINE_ROUTE);
                        }),
                        page_active: Rc::new(|cx| {
                            if !Desktop::global(cx).offline_supported {
                                return false;
                            }
                            Desktop::global(cx)
                                .main_shell
                                .as_ref()
                                .and_then(gpui::WeakEntity::upgrade)
                                .is_some_and(|shell| {
                                    shell.read(cx).active_route() == Some(&activity::OFFLINE_ROUTE)
                                })
                        }),
                        set_layout: Rc::new(|layout, cx| {
                            Desktop::set_pref(
                                cx,
                                fluxdown_ui_offline::LAYOUT_PREF,
                                serde_json::Value::from(layout),
                            );
                        }),
                    },
                    window,
                    cx,
                );
                view.set_feature_visible(visible, cx);
                view
            });
            let push = cx.new(|cx| {
                PushView::new(
                    translator.clone(),
                    settings_store.clone(),
                    PushHost {
                        open_account: Rc::new(|_, cx| activity::open_account(cx)),
                    },
                    cx,
                )
            });
            let downloads_title_bar =
                downloads.update(cx, |downloads, cx| downloads.new_title_bar(cx));

            let downloads_sidebar = downloads.read(cx).sidebar_state();
            let rss_sidebar = rss.read(cx).sidebar_state();
            let assistant_header =
                assistant.update(cx, |assistant, cx| assistant.new_panel_header(cx));
            // 推送通知页没有侧边菜单，不登记侧栏；RSS 的切换按钮由 shell 提供。
            let mut routes = Vec::new();
            let mut actions = Vec::new();
            for entry in ActivityEntry::ALL {
                let button_id = entry.button_id();
                match entry {
                    ActivityEntry::Downloads => routes.push(
                        ShellRoute::new(
                            crate::activity::DOWNLOADS_ROUTE,
                            button_id,
                            "activity-downloads-tooltip",
                            entry.label_key(),
                            Icon::new(FluxIcon::Download),
                            downloads.clone().into(),
                        )
                        .with_title_bar(downloads_title_bar.clone())
                        .with_sidebar(downloads_sidebar.clone()),
                    ),
                    ActivityEntry::Rss => routes.push(
                        ShellRoute::new(
                            crate::activity::RSS_ROUTE,
                            button_id,
                            "activity-rss-tooltip",
                            entry.label_key(),
                            Icon::new(FluxIcon::Rss),
                            rss.clone().into(),
                        )
                        .with_sidebar(rss_sidebar.clone()),
                    ),
                    ActivityEntry::Offline => routes.push(
                        ShellRoute::new(
                            crate::activity::OFFLINE_ROUTE,
                            button_id,
                            "activity-offline-tooltip",
                            entry.label_key(),
                            Icon::new(FluxIcon::CloudCog),
                            offline.clone().into(),
                        )
                        .on_activate({
                            let offline = offline.downgrade();
                            Rc::new(move |window, cx| {
                                if Desktop::global(cx).offline_supported
                                    && let Some(offline) = offline.upgrade()
                                {
                                    offline.update(cx, |offline, cx| offline.on_shown(window, cx));
                                }
                            })
                        }),
                    ),
                    ActivityEntry::Assistant => actions.push(
                        ShellAction::side_panel_toggle(
                            button_id,
                            "activity-assistant-tooltip",
                            entry.label_key(),
                            Icon::new(FluxIcon::Sparkles),
                        )
                        .layout_id(entry.layout_id())
                        .indicator({
                            let assistant = assistant.downgrade();
                            move |cx| {
                                assistant
                                    .upgrade()
                                    .is_some_and(|assistant| assistant.read(cx).badge_pending())
                            }
                        }),
                    ),
                    ActivityEntry::Webhooks => routes.push(ShellRoute::new(
                        crate::activity::WEBHOOKS_ROUTE,
                        button_id,
                        "activity-webhooks-tooltip",
                        entry.label_key(),
                        Icon::new(FluxIcon::Webhook),
                        push.clone().into(),
                    )),
                    ActivityEntry::Account => {
                        let host = Desktop::global(cx).account_host.clone();
                        let button = cx.new(|cx| {
                            AccountRailButton::new(
                                host,
                                ShellView::ACTION_BUTTON_SIZE,
                                |_, cx| activity::open_account(cx),
                                cx,
                            )
                        });
                        actions.push(
                            ShellAction::view(button_id, entry.label_key(), button.into())
                                .layout_id(entry.layout_id()),
                        );
                    }
                    ActivityEntry::Settings => actions.push(
                        ShellAction::new(
                            button_id,
                            "activity-settings-tooltip",
                            entry.label_key(),
                            Icon::new(FluxIcon::Settings),
                            move |_, cx| crate::windows::settings::open(cx),
                        )
                        .layout_id(entry.layout_id()),
                    ),
                }
            }
            let version_button = cx.new(|cx| {
                VersionButton::new(
                    translator.clone(),
                    settings_store.clone(),
                    VersionHost {
                        open_update_prompt: Rc::new(crate::windows::update_prompt::open),
                        check_update: Rc::new(crate::update_notices::check_now),
                        open_logs_folder: Rc::new(crate::menus::open_logs_folder),
                        open_about: Rc::new(crate::menus::open_about),
                    },
                    cx,
                )
            });
            let chrome = ShellChrome {
                widgets: crate::chrome_layout::widgets(&downloads, &version_button, cx),
                catalog: crate::chrome_layout::catalog(),
                on_layout_change: Rc::new(|value, cx| {
                    Desktop::set_pref(cx, crate::chrome_layout::CHROME_LAYOUT_PREF, value);
                }),
            };
            let assistant_for_focus = assistant.downgrade();
            let assistant_for_close = assistant.downgrade();
            let side_panel =
                ShellSidePanel::new(assistant_header, assistant.clone(), "assistantPanelClose")
                    .on_open(move |window, cx| {
                        let Ok(()) = assistant_for_focus
                            .update(cx, |assistant, cx| assistant.on_panel_open(window, cx))
                        else {
                            // 助手视图已随窗口释放，无需聚焦。
                            return;
                        };
                    })
                    .on_close(move |window, cx| {
                        let Ok(()) = assistant_for_close
                            .update(cx, |assistant, cx| assistant.on_panel_close(window, cx))
                        else {
                            // 助手视图已随窗口释放，无需归还焦点。
                            return;
                        };
                    });
            let shell = cx.new(|cx| {
                ShellView::new(translator.clone(), routes, actions, chrome, cx)
                    .with_side_panel(side_panel)
                    .on_entry_visibility_change(|layout_id, visible, cx| {
                        if let Some(pref_key) = crate::activity::pref_key_for_layout_id(layout_id) {
                            Desktop::set_pref(cx, pref_key, serde_json::Value::Bool(visible));
                        }
                    })
            });
            // 页面插槽不进 chrome 布局：编辑模式下由插槽自己提供外观切换。
            let title_bar_for_editing = downloads_title_bar.downgrade();
            cx.subscribe(&shell, move |_, event: &ChromeEditingChanged, cx| {
                let editing = event.0;
                let Ok(()) = title_bar_for_editing.update(cx, |title_bar, cx| {
                    title_bar.set_editing(editing, cx);
                }) else {
                    // 下载页插槽已随窗口释放，无需同步编辑态。
                    return;
                };
            })
            .detach();
            shell.update(cx, |shell, cx| {
                shell.observe_widget_source(&downloads, cx);
                // 版本条目被隐藏时，更新状态变化决定是否临时显示它。
                shell.observe_widget_source(&version_button, cx);
                // 面板收起或停在历史视图时有待确认的工具调用，助手按钮显示圆点（对话视图里确认卡片就在
                // 眼前，不重复提醒）；流式回答的逐帧更新不触发 shell 重绘。
                let had_pending = std::cell::Cell::new(false);
                cx.observe(&assistant, move |_, assistant, cx| {
                    let pending = assistant.read(cx).badge_pending();
                    if had_pending.replace(pending) != pending {
                        cx.notify();
                    }
                })
                .detach();
                let preferences = Desktop::preferences(cx).clone();
                activity::apply_visibility(shell, &preferences, cx);
                crate::chrome_layout::apply(shell, &preferences, cx);
                crate::menus::apply_menu_bar_visibility(shell, &preferences, cx);
            });

            let settings_for_categories = settings_store.clone();
            let translator_for_categories = translator.clone();
            let shutdown_status = crate::power::status(cx);
            let shutdown_port = crate::power::shutdown_port(cx);
            let game_mode_status = crate::game_mode::status(cx);
            let game_mode_port = crate::game_mode::port(cx);
            downloads.update(cx, |downloads, _| {
                let host = DownloadHostActions {
                    open_new_download: Some(Rc::new(|context, _, cx| {
                        crate::windows::new_download::open(cx, context);
                    })),
                    open_task_window: Some(Rc::new(|task_id, _, cx| {
                        crate::windows::task_detail::open(cx, task_id);
                    })),
                    open_download_diagnostics: Some(Rc::new(|task_id, _, cx| {
                        crate::windows::settings::reveal_download_diagnostics(cx, task_id);
                    })),
                    open_group_window: Some(Rc::new(|group_id, _, cx| {
                        crate::windows::group_detail::open(cx, group_id);
                    })),
                    open_queue_manager: Some(Rc::new(|_, cx| {
                        crate::windows::queue_manager::open(cx);
                    })),
                    open_add_device: Some(Rc::new(crate::account_host::open_add_device_dialog)),
                    rename_linked_device: Some(Rc::new(
                        crate::account_host::open_link_rename_dialog,
                    )),
                    unpair_linked_device: Some(Rc::new(crate::account_host::confirm_link_unpair)),
                    open_file_conflicts: Some(Rc::new(|window, cx| {
                        crate::windows::file_conflict::open_from_window(window, cx);
                    })),
                    open_category_editor: Some(Rc::new(move |id, window, cx| {
                        let translator = translator_for_categories.read(cx).clone();
                        fluxdown_ui_settings::open_category_editor(
                            settings_for_categories.clone(),
                            &translator,
                            id,
                            window,
                            cx,
                        );
                    })),
                    shutdown_status,
                    shutdown: shutdown_port,
                    game_mode_status,
                    game_mode: game_mode_port,
                    on_user_started: Some(Rc::new(crate::progress_windows::user_started)),
                    supports_create_from_torrent: Some(Rc::new(|cx| {
                        let session = Desktop::global(cx).session.read(cx);
                        session
                            .current_agent_snapshot()
                            .is_some_and(|snapshot| snapshot.daemon_connected)
                            && session.supports(
                                fluxdown_protocol::method::CAPABILITY_DAEMON_CREATE_FROM_TORRENT,
                            )
                    })),
                    run_plugin_command: Some(crate::plugin_contributions::command_runner()),
                    plugin_tab_view: Some(crate::plugin_contributions::tab_view_factory()),
                };
                downloads.set_host_actions(host);
            });

            attach(&session, &downloads, cx);
            attach(&session, &rss, cx);
            attach(&session, &offline, cx);
            attach(&session, &assistant, cx);
            {
                let desktop = Desktop::global_mut(cx);
                desktop.main_downloads = Some(downloads.downgrade());
                desktop.main_offline = Some(offline.downgrade());
                desktop.main_shell = Some(shell.downgrade());
                desktop.main_assistant = Some(assistant.downgrade());
            }
            crate::plugin_contributions::attach_main_window(cx);

            let view =
                cx.new(|cx| MainView::new(shell.clone(), translator, settings_store, window, cx));
            Desktop::global_mut(cx).main_view = Some(view.downgrade());
            let root = cx.new(|cx| Root::new(view, window, cx));
            if cfg!(windows) {
                let failures = downloads.update(cx, |view, cx| view.watch_visible_failed_tasks(cx));
                watch_tray_downloads(&root, &shell, &session, &failures, window, cx);
            }
            WindowRegistry::persist_bounds(RememberedWindow::Main, client, &root, window, cx);
            install_close_policy(window, cx);
            root
        },
        move |handle, cx| {
            // 启动前就已存在的入站配对请求、窗口尚未就绪时跳过的插件熔断提示：窗口就绪后补弹。
            cx.defer(crate::account_host::replay_pending);
            cx.defer(crate::plugin_notices::replay_pending);
            cx.defer(crate::update_notices::replay_pending);
            cx.defer(crate::service_notices::replay_pending);
            on_opened(handle, cx);
        },
    );
}

fn watch_tray_downloads(
    root: &gpui::Entity<Root>,
    shell: &gpui::Entity<ShellView>,
    session: &gpui::Entity<crate::session::AgentSession>,
    failures: &gpui::Entity<Vec<String>>,
    window: &mut Window,
    cx: &mut App,
) {
    let pending = Rc::new(std::cell::Cell::new(false));
    let last_attempt = Rc::new(std::cell::RefCell::new(None));
    let presentation = Rc::new(std::cell::Cell::new(0u64));
    let check = {
        let shell = shell.clone();
        let session = session.clone();
        let failures = failures.clone();
        let presentation = presentation.clone();
        move |window: &Window, cx: &App| {
            if !tray_downloads_visible(window, &shell, &session, cx)
                || pending.get()
                || uncovered_tray_cursor(
                    session.read(cx),
                    &last_attempt.borrow(),
                    presentation.get(),
                )
                .is_none()
            {
                return;
            }
            pending.set(true);
            let pending = pending.clone();
            let last_attempt = last_attempt.clone();
            let shell = shell.clone();
            let session = session.clone();
            let failures = failures.clone();
            let presentation = presentation.clone();
            let handle = window.window_handle();
            let client = Desktop::global(cx).client.clone();
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let cursor = cx.update(|cx| {
                        match handle.update(cx, |_, window, cx| {
                            if !tray_downloads_visible(window, &shell, &session, cx) {
                                return None;
                            }
                            let revision = presentation.get();
                            let (snapshot, relevant) = uncovered_tray_cursor(
                                session.read(cx),
                                &last_attempt.borrow(),
                                revision,
                            )?;
                            let params = serde_json::json!({
                                "epoch": snapshot.epoch,
                                "sequence": snapshot.sequence,
                                "seenFailures": failures.read(cx),
                            });
                            Some(((snapshot.epoch.clone(), relevant, revision), params))
                        }) {
                            Ok(cursor) => cursor,
                            Err(error) => {
                                log::debug!("tray acknowledgement window released: {error:#}");
                                None
                            }
                        }
                    });
                    let Some((cursor, params)) = cursor else {
                        break;
                    };
                    use fluxdown_protocol::method::AGENT_PLATFORM_ACK_TRAY_DOWNLOADS;
                    let result = client
                        .call::<_, serde_json::Value>(
                            AGENT_PLATFORM_ACK_TRAY_DOWNLOADS,
                            Some(params),
                        )
                        .await;
                    if !complete_tray_ack(&mut last_attempt.borrow_mut(), cursor, result) {
                        continue;
                    }
                    // Events received while the request was in flight did not schedule a timer.
                    // Exit immediately if there are no newer relevant events.
                    let covered = cx.update(|cx| {
                        uncovered_tray_cursor(
                            session.read(cx),
                            &last_attempt.borrow(),
                            presentation.get(),
                        )
                        .is_none()
                    });
                    if covered {
                        break;
                    }
                }
                pending.set(false);
            })
            .detach();
        }
    };
    let check = Rc::new(check);
    root.update(cx, |_, cx| {
        let activation = check.clone();
        cx.observe_window_activation(window, move |_, window, cx| activation(window, cx))
            .detach();
        let route = check.clone();
        cx.observe_in(shell, window, move |_, _, window, cx| route(window, cx))
            .detach();
        let viewport = check.clone();
        cx.observe_in(failures, window, move |_, _, window, cx| {
            presentation.set(presentation.get().wrapping_add(1));
            viewport(window, cx);
        })
        .detach();
        let readiness = check.clone();
        cx.subscribe_in(
            session,
            window,
            move |_, _, _: &crate::session::SessionSignal, window, cx| readiness(window, cx),
        )
        .detach();
        check(window, cx);
    });
}

fn tray_downloads_visible(
    window: &Window,
    shell: &gpui::Entity<ShellView>,
    session: &gpui::Entity<crate::session::AgentSession>,
    cx: &App,
) -> bool {
    window.is_window_active()
        && !crate::onboarding::is_active(cx)
        && shell.read(cx).active_route() == Some(&crate::activity::DOWNLOADS_ROUTE)
        && session.read(cx).tray_downloads_ready()
}

// Epoch, last relevant task event, and revision of the displayed failures.
type TrayAckCursor = (String, u64, u64);

fn uncovered_tray_cursor<'a>(
    view: &'a crate::session::AgentSession,
    last: &Option<TrayAckCursor>,
    revision: u64,
) -> Option<(&'a fluxdown_protocol::Snapshot, u64)> {
    let snapshot = view.latest()?;
    let relevant = view.tray_downloads_sequence();
    (!tray_cursor_covered(last, &snapshot.epoch, relevant, revision))
        .then_some((snapshot, relevant))
}

fn tray_cursor_covered(
    last: &Option<TrayAckCursor>,
    epoch: &str,
    relevant: u64,
    revision: u64,
) -> bool {
    last.as_ref().is_some_and(|(sent_epoch, sent, shown)| {
        sent_epoch == epoch && *sent >= relevant && *shown == revision
    })
}

fn complete_tray_ack(
    last: &mut Option<TrayAckCursor>,
    cursor: TrayAckCursor,
    result: Result<serde_json::Value, fluxdown_protocol::RpcErrorData>,
) -> bool {
    if let Err(error) = result {
        log::debug!("failed to acknowledge tray downloads: {:?}", error.code);
        if error.retryable {
            return false;
        }
    }
    *last = Some(cursor);
    true
}

#[cfg(test)]
#[test]
fn tray_ack_retries_without_waiting_for_a_new_cursor() {
    use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData};

    let cursor = ("epoch".into(), 7, 1);
    let mut last = None;
    assert!(!complete_tray_ack(
        &mut last,
        cursor.clone(),
        Err(RpcErrorData::new(ApplicationErrorCode::Internal, true)),
    ));
    assert!(!tray_cursor_covered(&last, "epoch", 7, 1));
    assert!(complete_tray_ack(
        &mut last,
        cursor,
        Ok(serde_json::json!({"ok": true})),
    ));
    assert!(tray_cursor_covered(&last, "epoch", 7, 1));
    assert!(!tray_cursor_covered(&last, "epoch", 8, 1));
    // Scrolling a failure into view must send a receipt even without a new daemon event.
    assert!(!tray_cursor_covered(&last, "epoch", 7, 2));
}

/// 导入闸门挂起状态同步到下载页：挂起期间「全部开始」必须可点（它是唯一解除入口）。
fn watch_import_suspension(
    client: &crate::agent_client::AgentClient,
    downloads: &gpui::Entity<DownloadView>,
    cx: &mut App,
) {
    let mut state = client.submissions.subscribe();
    let suspended = state.borrow_and_update().suspended();
    downloads.update(cx, |view, cx| view.set_import_suspended(suspended, cx));
    let downloads = downloads.downgrade();
    cx.spawn(async move |cx| {
        while state.changed().await.is_ok() {
            let suspended = state.borrow_and_update().suspended();
            if downloads
                .update(cx, |view, cx| view.set_import_suspended(suspended, cx))
                .is_err()
            {
                // 主窗口已关闭：重建时会重新订阅。
                return;
            }
        }
        log::debug!("download submission state channel closed");
    })
    .detach();
}

/// 关闭策略：原生关闭按钮（`windowShouldClose:`）与 ⌘W 共用一份判定。
fn install_close_policy(window: &mut Window, cx: &mut App) {
    window.on_window_should_close(cx, should_close);
}

/// 主窗口关闭：agent 托盘驻留 → 只关窗（最后一个窗口关闭后界面进程退出，下载与队列在后台
/// 继续）；否则等同「退出」——有活跃任务时先确认，随后完全退出（后台随界面一起停止）。
/// 尚未收到首个快照时驻留策略未知，按只关窗处理，绝不误停后台。
pub fn should_close(window: &mut Window, cx: &mut App) -> bool {
    let desktop = Desktop::global(cx);
    if desktop.shell.resident || desktop.session.read(cx).latest().is_none() {
        return true;
    }
    if Desktop::active_task_count(cx) == 0 {
        crate::lifecycle::quit_everything(cx);
    } else {
        confirm_active_tasks(window, cx, |_window, cx| {
            crate::lifecycle::quit_everything(cx);
        });
    }
    false
}
