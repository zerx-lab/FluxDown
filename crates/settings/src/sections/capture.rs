//! 下载接管：浏览器扩展与油猴脚本、剪贴板监听、默认打开方式。

use fluxdown_protocol::browser_extension::{BrowserExtensionEntryDto, BrowserKind};
use fluxdown_protocol::capture_link::OpenAssociation;
use fluxdown_ui_components::{ButtonVariant, FluxIcon, button, loading_button, tooltip_view};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, Entity, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui_component::h_flex;

use super::SectionContext;
use crate::store::{BROWSER_EXTENSION_INSTALL, BROWSER_EXTENSION_LOAD, SettingsStore};
use crate::ui::{Control, NavGroup, SettingsPage, SettingsRow, SettingsSection};

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    ctx.page(
        "capture",
        NavGroup::Download,
        "Capture",
        FluxIcon::AppWindow,
    )
    .sections([
        browser_section(ctx, cx),
        clipboard_section(ctx, cx),
        open_with_section(ctx, cx),
    ])
}

fn clipboard_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let watching = ctx
        .store
        .read(cx)
        .pref_bool("general.clipboard_watch", false);
    ctx.section("Clipboard").row(
        ctx.setting(
            "ClipboardWatch",
            ctx.pref_switch("general.clipboard_watch", false),
        )
        .kids(
            watching,
            ctx.needs_on("ClipboardWatch"),
            [
                ctx.setting(
                    "ClipboardWatchProbe",
                    ctx.pref_switch("general.clipboard_watch_probe", true),
                ),
                ctx.setting(
                    "ClipboardWatchExtensions",
                    ctx.pref_input("general.clipboard_watch_extensions", ""),
                ),
            ],
        ),
    )
}

fn open_with_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    [
        ("TorrentFileAssociation", OpenAssociation::Torrent),
        ("MagnetLinkAssociation", OpenAssociation::Magnet),
        ("Ed2kLinkAssociation", OpenAssociation::Ed2k),
    ]
    .into_iter()
    .fold(ctx.section("OpenWith"), |section, (name, association)| {
        section.row(
            ctx.setting(name, association_switch(ctx, association))
                .disabled(!association_supported(ctx, association, cx)),
        )
    })
}

fn association_supported(ctx: &SectionContext, association: OpenAssociation, cx: &App) -> bool {
    ctx.store.read(cx).association_supported(association)
}

/// 默认打开方式开关。
fn association_switch(ctx: &SectionContext, association: OpenAssociation) -> Control {
    let get = ctx.store();
    let set = ctx.store();
    Control::switch(
        move |cx: &App| get.read(cx).association_enabled(association),
        move |value, cx: &mut App| {
            set.update(cx, |store, cx| {
                store.set_association(association, value, cx)
            });
        },
    )
}

/// 浏览器扩展：每个浏览器一行（安装状态 + 一键安装 + 前往商店）。进入时按需检测；每次打开设置
/// 窗口重新放行一次（扩展可能已在浏览器里启用 / 移除），旧结果保留到新结果到达。断线只读时
/// 不发，失败后本轮不再重发。
fn browser_section(ctx: &SectionContext, cx: &mut App) -> SettingsSection {
    let store = ctx.store.read(cx);
    if !store.is_read_only()
        && !store.in_flight(BROWSER_EXTENSION_LOAD)
        && !store.load_attempted(BROWSER_EXTENSION_LOAD)
        && ctx
            .store
            .update(cx, |store, _| store.begin_load(BROWSER_EXTENSION_LOAD))
    {
        ctx.store
            .update(cx, |store, cx| store.load_browser_extensions(cx));
    }
    let status = ctx.store.read(cx).browser_extensions().cloned();
    let section = BrowserKind::ALL
        .into_iter()
        .fold(ctx.section("Browser"), |section, kind| {
            let entry = status
                .as_ref()
                .and_then(|status| status.browsers.iter().find(|entry| entry.browser == kind));
            section.row(browser_extension_row(ctx, kind, entry))
        });
    let store = ctx.store();
    let label = ctx.t("browserExtensionRefreshButton");
    let hint = ctx.t("browserExtensionRefreshDesc");
    section
        .action(move |cx| refresh_button(&store, label.clone(), hint.clone(), cx))
        .row(super::api::takeover_row(ctx, cx))
}

/// 在浏览器里启用 / 移除扩展后无需重开设置：手动重新检测。
fn refresh_button(
    store: &Entity<SettingsStore>,
    label: SharedString,
    hint: SharedString,
    cx: &App,
) -> AnyElement {
    let (checking, read_only) = {
        let store = store.read(cx);
        (store.is_busy(BROWSER_EXTENSION_LOAD), store.is_read_only())
    };
    let store = store.clone();
    loading_button(
        "capture-ext-refresh",
        label,
        ButtonVariant::Ghost,
        checking,
        cx,
    )
    .disabled(checking || read_only)
    .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
    .on_click(move |_, _, cx| {
        store.update(cx, |store, cx| store.load_browser_extensions(cx));
    })
    .into_any_element()
}

/// 状态说明的 i18n 键与版本参数；状态未加载时为 `None`。
fn browser_extension_state(
    entry: Option<&BrowserExtensionEntryDto>,
) -> Option<(&'static str, Option<&str>)> {
    let entry = entry?;
    Some(if !entry.browser_installed {
        ("browserExtensionBrowserMissing", None)
    } else if let Some(version) = entry.extension_version.as_deref() {
        ("browserExtensionInstalledVersion", Some(version))
    } else if entry.external_registered {
        ("browserExtensionPendingEnable", None)
    } else if entry.external_supported {
        ("browserExtensionNotInstalled", None)
    } else {
        ("browserExtensionNotInstalledStoreOnly", None)
    })
}

/// 安装按钮的形态：未安装「安装」；已登记但未检测到扩展（提示被忽略、浏览器未重启）可「重新安装」；
/// 已安装只显示状态（扩展由商店自动更新；在浏览器里移除后回到前两种）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExtensionAction {
    Install,
    Pending,
    Installed,
}

fn browser_extension_action(entry: Option<&BrowserExtensionEntryDto>) -> ExtensionAction {
    match entry {
        Some(entry) if entry.extension_version.is_some() => ExtensionAction::Installed,
        Some(entry) if entry.external_registered => ExtensionAction::Pending,
        _ => ExtensionAction::Install,
    }
}

fn browser_extension_install_variant(
    action: ExtensionAction,
    browser_installed: bool,
) -> ButtonVariant {
    if action == ExtensionAction::Install && browser_installed {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    }
}

fn browser_extension_row(
    ctx: &SectionContext,
    kind: BrowserKind,
    entry: Option<&BrowserExtensionEntryDto>,
) -> SettingsRow {
    let store = ctx.store();
    let browser_installed = entry.is_some_and(|entry| entry.browser_installed);
    let action = browser_extension_action(entry);
    let install_label = ctx.t(match action {
        ExtensionAction::Install => "browserExtensionInstall",
        ExtensionAction::Pending => "browserExtensionReinstall",
        ExtensionAction::Installed => "browserExtensionInstalledButton",
    });
    let store_label = ctx.t("browserExtensionOpenStore");
    let mut row = SettingsRow::new(
        SharedString::from(kind.label()),
        Control::custom(move |disabled, _key, _window, cx: &mut App| {
            let tokens = active_theme(cx).tokens();
            let (installing, busy) = {
                let store = store.read(cx);
                (
                    store.is_busy_tagged(BROWSER_EXTENSION_INSTALL, kind.as_str()),
                    store.in_flight(BROWSER_EXTENSION_INSTALL),
                )
            };
            let install_store = store.clone();
            let store_url = kind.store_url();
            h_flex()
                .gap(tokens.spacing.sm)
                .child(
                    button(
                        SharedString::from(format!("capture-ext-store-{}", kind.as_str())),
                        store_label.clone(),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .on_click(move |_, _, cx| cx.open_url(store_url)),
                )
                .child(
                    loading_button(
                        SharedString::from(format!("capture-ext-install-{}", kind.as_str())),
                        install_label.clone(),
                        browser_extension_install_variant(action, browser_installed),
                        installing,
                        cx,
                    )
                    // 已安装时不重复安装（由商店自动更新；在浏览器里移除后会回到可安装）。
                    .disabled(
                        disabled
                            || busy
                            || !browser_installed
                            || action == ExtensionAction::Installed,
                    )
                    .on_click(move |_, _, cx| {
                        install_store
                            .update(cx, |store, cx| store.install_browser_extension(kind, cx));
                    }),
                )
        }),
    )
    .keywords([
        ctx.t("setBrowserExtensionRefresh"),
        ctx.t("setBrowserExtensionRefreshKeywords"),
    ]);
    if let Some((key, version)) = browser_extension_state(entry) {
        let text = match version {
            Some(version) => ctx.translator.text_with(key, &[("version", version)]),
            None => ctx.translator.text(key).to_owned(),
        };
        row = row.description(text);
    }
    row
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::browser_extension::{BrowserExtensionEntryDto, BrowserKind};
    use fluxdown_ui_components::ButtonVariant;

    use super::{
        ExtensionAction, browser_extension_action, browser_extension_install_variant,
        browser_extension_state,
    };

    #[test]
    fn browser_extension_install_button_only_offers_install_when_nothing_is_added() {
        let entry = |version: Option<&str>, registered: bool| BrowserExtensionEntryDto {
            browser: BrowserKind::Edge,
            browser_installed: true,
            extension_version: version.map(str::to_owned),
            external_registered: registered,
            external_supported: true,
        };
        assert_eq!(browser_extension_action(None), ExtensionAction::Install);
        assert_eq!(
            browser_extension_action(Some(&entry(None, false))),
            ExtensionAction::Install
        );
        assert_eq!(
            browser_extension_action(Some(&entry(None, true))),
            ExtensionAction::Pending
        );
        assert_eq!(
            browser_extension_action(Some(&entry(Some("0.6.8"), true))),
            ExtensionAction::Installed
        );
    }

    #[test]
    fn browser_extension_install_variant_uses_primary_only_when_installable() {
        assert_eq!(
            browser_extension_install_variant(ExtensionAction::Install, true),
            ButtonVariant::Primary
        );
        assert_eq!(
            browser_extension_install_variant(ExtensionAction::Install, false),
            ButtonVariant::Secondary
        );
        assert_eq!(
            browser_extension_install_variant(ExtensionAction::Pending, true),
            ButtonVariant::Secondary
        );
        assert_eq!(
            browser_extension_install_variant(ExtensionAction::Installed, true),
            ButtonVariant::Secondary
        );
    }

    #[test]
    fn browser_extension_state_prefers_missing_then_installed_then_pending() {
        let entry = |installed: bool, version: Option<&str>, registered: bool, supported: bool| {
            BrowserExtensionEntryDto {
                browser: BrowserKind::Chrome,
                browser_installed: installed,
                extension_version: version.map(str::to_owned),
                external_registered: registered,
                external_supported: supported,
            }
        };
        assert_eq!(browser_extension_state(None), None);
        let cases = [
            (
                entry(false, Some("0.6.8"), true, true),
                "browserExtensionBrowserMissing",
            ),
            (
                entry(true, Some("0.6.8"), true, true),
                "browserExtensionInstalledVersion",
            ),
            (
                entry(true, None, true, true),
                "browserExtensionPendingEnable",
            ),
            (
                entry(true, None, false, true),
                "browserExtensionNotInstalled",
            ),
            (
                entry(true, None, false, false),
                "browserExtensionNotInstalledStoreOnly",
            ),
        ];
        for (entry, key) in cases {
            assert_eq!(
                browser_extension_state(Some(&entry)).map(|(k, _)| k),
                Some(key)
            );
        }
        assert_eq!(
            browser_extension_state(Some(&entry(true, Some("0.6.8"), false, true))),
            Some(("browserExtensionInstalledVersion", Some("0.6.8")))
        );
    }
}
