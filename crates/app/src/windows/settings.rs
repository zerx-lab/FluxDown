//! 设置窗口：账户 / 扩展视图各自 attach 会话；边界持久化。

use std::rc::Rc;
use std::sync::Arc;

use fluxdown_ui_account::{AccountView, ReferralView};
use fluxdown_ui_extensions::{ExtensionsEvent, ExtensionsView};
use fluxdown_ui_i18n::keys;
use fluxdown_ui_settings::{
    CrumbSlot, DownloadDiagnosticsAction, SettingsContentSlots, SettingsTarget, SettingsView,
    VisibleSlot,
};
use fluxdown_ui_shell::{AuxiliaryWindowView, auxiliary_window_options};
use gpui::{App, AppContext as _, Context, Window, px, size};
use gpui_component::Root;

use crate::{
    app::Desktop,
    capability_ports::AgentExtensionsPort,
    session::attach,
    windows::{RememberedWindow, WindowKey, WindowRegistry},
};

const SETTINGS_WINDOW_SIZE: gpui::Size<gpui::Pixels> = size(px(1240.), px(760.));

pub fn open(cx: &mut App) {
    let desktop = Desktop::global(cx);
    let translator = desktop.translator.clone();
    let session = desktop.session.clone();
    let client = desktop.client.clone();
    let settings_store = desktop.settings_store.clone();
    let account_host = desktop.account_host.clone();
    let referral_visibility = desktop.referral_visibility.clone();
    let title = translator.read(cx).text(keys::SETTINGS).to_owned();
    let mut options = auxiliary_window_options(title);
    options.window_min_size = Some(size(px(1000.), px(600.)));
    WindowRegistry::restore_bounds(
        RememberedWindow::Settings,
        &mut options,
        SETTINGS_WINDOW_SIZE,
        cx,
    );

    WindowRegistry::open_or_focus(cx, WindowKey::Settings, options, move |window, cx| {
        let extensions_port = Arc::new(AgentExtensionsPort::new(client.clone()));
        let account =
            cx.new(|cx| AccountView::new(translator.clone(), account_host.clone(), window, cx));
        let extensions = cx.new(|cx| ExtensionsView::new(translator.clone(), extensions_port, cx));
        let referral = cx.new(|cx| ReferralView::new(account_host.clone(), window, cx));
        let settings = cx.new(|cx| {
            SettingsView::new(
                translator.clone(),
                settings_store,
                SettingsContentSlots {
                    account: Some(account.clone().into()),
                    extensions: Some(CrumbSlot {
                        view: extensions.clone().into(),
                        crumb: extensions.read(cx).crumb(),
                    }),
                    referral: Some(VisibleSlot {
                        view: referral.clone().into(),
                        visible: referral_visibility,
                    }),
                    activity_bar: crate::activity::toggles(cx),
                    // 点击发生在设置窗口的 update 栈内；开 / 置前更新窗口延后到栈外。
                    open_update_prompt: Some(Rc::new(|cx: &mut App| {
                        cx.defer(crate::windows::update_prompt::open);
                    })),
                },
                window,
                cx,
            )
        });
        Desktop::global_mut(cx).settings_view = Some(settings.downgrade());
        cx.subscribe(&settings, |_, event: &DownloadDiagnosticsAction, cx| {
            // Only navigate. The destination retains its own user confirmation flow.
            match event.action.as_str() {
                "queue" => cx.defer(crate::windows::queue_manager::open),
                "retry" => {
                    let task_id = event.task_id.clone();
                    cx.defer(move |cx| crate::windows::task_detail::open(cx, task_id));
                }
                "selection" => {
                    let task_id = event.task_id.clone();
                    cx.defer(move |cx| crate::windows::selection::reveal_for_task(cx, task_id));
                }
                _ => {}
            }
        })
        .detach();
        attach(&session, &extensions, cx);
        extensions.update(cx, |extensions, cx| {
            extensions
                .set_plugin_view_factory(crate::plugin_contributions::dialog_view_factory(), cx);
        });
        cx.subscribe(&extensions, |_, event, cx| match event {
            ExtensionsEvent::OpenPluginView { plugin, view } => {
                let plugin = (**plugin).clone();
                let view = view.clone();
                // 事件在设置窗口的 update 栈内分发；开新窗口延后到栈外。
                cx.defer(move |cx| crate::windows::plugin::open(cx, &plugin, &view));
            }
            // 与活动栏账户按钮同一入口：聚焦设置窗口并定位到账户页（内部自行 defer）。
            ExtensionsEvent::OpenAccount => crate::activity::open_account(cx),
        })
        .detach();
        let window_view = cx.new(|cx| {
            AuxiliaryWindowView::new(translator, keys::SETTINGS, settings.into(), cx)
                .content_paints_panes()
        });
        let root = cx.new(|cx| Root::new(window_view, window, cx));
        WindowRegistry::persist_bounds(RememberedWindow::Settings, client, &root, window, cx);
        root
    });
}

/// 打开（或聚焦）设置窗口并定位到 `target`。
pub fn reveal(cx: &mut App, target: SettingsTarget) {
    reveal_with(cx, move |view, window, cx| view.reveal(&target, window, cx));
}

pub(super) fn reveal_download_diagnostics(cx: &mut App, task_id: String) {
    reveal_with(cx, move |view, window, cx| {
        view.reveal_download_diagnostics(task_id, window, cx);
    });
}

#[cfg(target_os = "macos")]
pub(super) fn reveal_rss_diagnosis(cx: &mut App, event: &fluxdown_ui_rss::RssDiagnosis) {
    let current = event.current.clone();
    let task = event.task_id.clone();
    let created = event.created.clone();
    cx.defer(move |cx| {
        if *current.read(cx) {
            reveal_now(cx, move |view, window, cx| {
                view.reveal_rss_diagnosis(task, created, current, window, cx);
            });
        }
    });
}

/// 一律 defer：菜单 / 快捷键 / 命令面板触发时都处于活动窗口的 update 栈内
/// （`App::dispatch_action` 经活动窗口分发），同步 `handle.update` 会静默失败。
fn reveal_with(
    cx: &mut App,
    reveal: impl FnOnce(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) {
    cx.defer(move |cx| reveal_now(cx, reveal));
}

fn reveal_now(
    cx: &mut App,
    reveal: impl FnOnce(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) {
    open(cx);
    WindowRegistry::reveal_settings(cx, move |handle, cx| {
        let Some(view) = Desktop::global(cx)
            .settings_view
            .as_ref()
            .and_then(gpui::WeakEntity::upgrade)
        else {
            return;
        };
        if let Err(error) = handle.update(cx, |_, window, cx| {
            view.update(cx, |view, cx| reveal(view, window, cx));
        }) {
            log::debug!("view or window released before lifecycle update: {error:#}");
        }
    });
}
