//! 关于：版本、软件更新、日志导出、浏览器扩展一键安装与捐赠链接。

use fluxdown_protocol::browser_extension::{BrowserExtensionEntryDto, BrowserKind};
use fluxdown_protocol::{ReleaseNoteDto, UpdateInstallKind, UpdatePhase, method};
use fluxdown_ui_components::{
    ButtonVariant, FluxIcon, button, icon_button, loading_button, tooltip_view,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, FontWeight, Image, ImageFormat, IntoElement as _, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, div, img, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::text::TextView;
use gpui_component::{Icon, h_flex, v_flex};
use serde_json::json;
use std::sync::{Arc, LazyLock};

use super::SectionContext;
use crate::store::{BROWSER_EXTENSION_INSTALL, BROWSER_EXTENSION_LOAD};
use crate::ui::{Control, SettingsPage, SettingsRow, SettingsSection, body_text, meta_text};
use crate::update_view;

pub(crate) const APP_VERSION: &str = fluxdown_protocol::APP_VERSION;
const WEBSITE: &str = "https://fluxdown.com";
const DONATE: &str = "https://fluxdown.com/sponsor";
const DB_IP: &str = "https://db-ip.com";
const FLAG_ICONS: &str = "https://github.com/lipis/flag-icons";
/// 设备本地偏好：为真时关于页不显示「推荐软件」区块（用户点了关闭）。
const HIDE_RECOMMENDED_PREF: &str = "ui.hide_about_recommended";

/// 关于页「推荐软件」的一项。`os` 取 `std::env::consts::OS` 的值（`windows` / `macos` / `linux`），
/// 只在列出的平台显示；当前平台没有任何一项时整块不显示。
struct RecommendedApp {
    id: &'static str,
    name_key: &'static str,
    desc_key: &'static str,
    url: &'static str,
    logo_png: &'static [u8],
    os: &'static [&'static str],
}

const RECOMMENDED_APPS: &[RecommendedApp] = &[RecommendedApp {
    id: "guohe-view",
    name_key: "aboutGuoheViewName",
    desc_key: "aboutGuoheViewDesc",
    url: "https://pic.ghxi.com/",
    // 取自果核看图官网 logo，缩放为 PNG 内嵌。
    logo_png: include_bytes!("../../../../assets/partners/guohe_view.png"),
    os: &["windows"],
}];

/// 与 [`RECOMMENDED_APPS`] 同序的图标，进程内只解码一次。
static RECOMMENDED_LOGOS: LazyLock<Vec<Arc<Image>>> = LazyLock::new(|| {
    RECOMMENDED_APPS
        .iter()
        .map(|app| Arc::new(Image::from_bytes(ImageFormat::Png, app.logo_png.to_vec())))
        .collect()
});

/// `os` 平台上可见的推荐项下标（对应 [`RECOMMENDED_APPS`] / [`RECOMMENDED_LOGOS`]）。
fn recommended_for(os: &str) -> Vec<usize> {
    RECOMMENDED_APPS
        .iter()
        .enumerate()
        .filter(|(_, app)| app.os.contains(&os))
        .map(|(index, _)| index)
        .collect()
}
/// 更新说明正文的行高（字号倍数）：多行列表项与中文长句比控件文字需要更宽松的行距。
const RELEASE_NOTES_LINE_HEIGHT: f32 = 1.6;

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    let hidden = ctx
        .store()
        .read(cx)
        .pref(HIDE_RECOMMENDED_PREF)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let recommended = if hidden {
        Vec::new()
    } else {
        recommended_for(std::env::consts::OS)
    };
    SettingsPage::new(
        "about",
        ctx.t("settingsCatAbout"),
        ctx.t("settingsCatAboutDesc"),
        FluxIcon::Info,
    )
    .sections(
        [
            Some(version_section(ctx)),
            Some(update_section(ctx, cx)),
            Some(logs_section(ctx, cx)),
            Some(browser_extension_section(ctx, cx)),
            Some(links_section(ctx)),
            (!recommended.is_empty()).then(|| recommended_section(ctx, &recommended)),
            Some(open_source_section(ctx)),
        ]
        .into_iter()
        .flatten(),
    )
}

fn version_section(ctx: &SectionContext) -> SettingsSection {
    let version = SharedString::from(format!("v{APP_VERSION}"));
    let protocol = SharedString::from(fluxdown_protocol::PROTOCOL_VERSION.to_string());
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let copy = ctx.t("copyDiagnosticInfo");
    SettingsSection::new()
        .title(SharedString::from("FluxDown"))
        .row(ctx.item(
            "currentVersion",
            None,
            Control::custom(move |_, _, _, cx: &mut App| {
                let store = store.clone();
                let translator = translator.clone();
                h_flex()
                    .gap(active_theme(cx).tokens().spacing.sm)
                    .items_center()
                    .child(body_text(cx).child(version.clone()))
                    .child(
                        button(
                            "about-copy-diagnostics",
                            copy.clone(),
                            ButtonVariant::Secondary,
                            cx,
                        )
                        .on_click(move |_, window, cx| {
                            crate::version_button::copy_diagnostics(
                                &store,
                                &translator,
                                window,
                                cx,
                            );
                        }),
                    )
            }),
        ))
        .row(ctx.item(
            "protocolVersionLabel",
            None,
            Control::custom(move |_, _, _, cx: &mut App| body_text(cx).child(protocol.clone())),
        ))
}

fn update_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let channels = vec![
        (SharedString::from("stable"), ctx.t("updateChannelStable")),
        (
            SharedString::from("frontier"),
            ctx.t("updateChannelFrontier"),
        ),
    ];
    let store = ctx.store.read(cx);
    let silent_supported = matches!(
        store.update_status().install_kind,
        UpdateInstallKind::WindowsSetup
            | UpdateInstallKind::WindowsPortable
            | UpdateInstallKind::MacosApp
            | UpdateInstallKind::LinuxAppImage
            | UpdateInstallKind::LinuxPortable
    );
    let auto_check = store.pref_bool("general.auto_check_update", true);
    let mut section = SettingsSection::new()
        .title(ctx.t("softwareUpdate"))
        .row(ctx.item(
            "updateChannel",
            Some("updateChannelDesc"),
            ctx.pref_dropdown("general.update_channel", "stable", channels),
        ))
        .row(ctx.item(
            "autoCheckUpdate",
            Some("autoCheckUpdateBackgroundDesc"),
            ctx.pref_switch("general.auto_check_update", true),
        ));
    if silent_supported {
        section = section.row(
            ctx.item(
                "silentAutoUpdate",
                Some("silentAutoUpdateDesc"),
                ctx.pref_switch("general.silent_auto_update", false),
            )
            .disabled(!auto_check),
        );
    }
    section.row(ctx.item(
        "checkUpdate",
        Some("checkUpdateDesc"),
        check_update_control(ctx),
    ))
}

fn check_update_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let open_update_prompt = ctx.open_update_prompt.clone();
    Control::custom(move |disabled, _key, _window, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        let (status, busy_checking, installing, cancelling) = {
            let store = store.read(cx);
            (
                store.update_status().clone(),
                store.is_busy("update"),
                store.is_busy("updateInstall"),
                store.is_busy("updateCancel"),
            )
        };
        // 后台自动检查也让按钮转圈；「检查中」状态行由按钮 loading 承担，不再单独显示。
        let checking = busy_checking || status.phase == UpdatePhase::Checking;
        let lines: Vec<SharedString> = [
            update_view::status_line(&status).filter(|_| status.phase != UpdatePhase::Checking),
            update_view::manual_line(&status),
        ]
        .into_iter()
        .flatten()
        .map(|line| SharedString::from(line.text(&translator)))
        .collect();
        let manual_url = update_view::manual_url(&status).map(str::to_owned);
        let mut buttons = h_flex().gap(tokens.spacing.sm).items_center();
        // 更新日志在独立的更新窗口里滚动阅读，关于页只放入口，不在这里展开长列表。
        if let Some(open) = open_update_prompt
            .clone()
            .filter(|_| !status.notes.is_empty())
        {
            buttons = buttons.child(
                button(
                    "about-release-notes",
                    SharedString::from(translator.text("viewReleaseNotes").to_owned()),
                    ButtonVariant::Ghost,
                    cx,
                )
                .on_click(move |_, _, cx| open(cx)),
            );
        }
        if update_view::can_cancel(&status) {
            let cancel_store = store.clone();
            buttons = buttons.child(
                loading_button(
                    "about-update-cancel",
                    SharedString::from(translator.text("cancel").to_owned()),
                    ButtonVariant::Secondary,
                    cancelling,
                    cx,
                )
                .disabled(disabled || cancelling)
                .on_click(move |_, _, cx| {
                    cancel_store.update(cx, |store, cx| store.cancel_update(cx));
                }),
            );
        }
        if update_view::can_install(&status) {
            let install_store = store.clone();
            buttons = buttons.child(
                loading_button(
                    "about-update-install",
                    SharedString::from(translator.text("updateRestartNow").to_owned()),
                    ButtonVariant::Primary,
                    installing,
                    cx,
                )
                .disabled(disabled || installing)
                .on_click(move |_, _, cx| {
                    install_store.update(cx, |store, cx| store.install_update(cx));
                }),
            );
        }
        if let Some(url) = manual_url {
            buttons = buttons.child(
                button(
                    "about-update-open-site",
                    SharedString::from(translator.text("updateFailedOpenSite").to_owned()),
                    ButtonVariant::Primary,
                    cx,
                )
                .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        let check_store = store.clone();
        buttons = buttons.child(
            loading_button(
                "about-check-update",
                SharedString::from(translator.text("checkUpdate").to_owned()),
                ButtonVariant::Secondary,
                checking,
                cx,
            )
            .disabled(disabled || checking)
            .on_click(move |_, _, cx| {
                check_store.update(cx, |store, cx| {
                    let channel = store.pref_str("general.update_channel", "stable");
                    store.check_update(Some(channel), cx);
                });
            }),
        );
        v_flex()
            .gap(tokens.spacing.xs)
            .items_end()
            .children(lines.into_iter().map(|line| meta_text(cx).child(line)))
            .child(buttons)
    })
}

/// 更新说明列表（最多 10 个版本，按界面语言取对应段落）；由独立的更新窗口展示。
/// 每个版本的标题统一为「v版本 + 发布日期」，正文开头与之重复的版本标题会被去掉。
pub(crate) fn release_notes(notes: Vec<ReleaseNoteDto>, locale: &str, cx: &App) -> gpui::Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens().clone();
    let extended = theme.extended().clone();
    v_flex()
        .w_full()
        .gap(tokens.spacing.lg)
        .children(notes.into_iter().take(10).enumerate().map(|(index, note)| {
            let body =
                strip_version_heading(localized_release_body(&note.body, locale), &note.version)
                    .to_owned();
            let date =
                release_date(&note.published_at).map(|date| SharedString::from(date.to_owned()));
            let markdown = (!body.is_empty()).then(|| {
                div()
                    .w_full()
                    .text_size(tokens.typography.sm.size)
                    .line_height(relative(RELEASE_NOTES_LINE_HEIGHT))
                    .text_color(tokens.colors.foreground)
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("release-notes-{}", note.version)),
                            body,
                        )
                        .selectable(true)
                        .w_full(),
                    )
            });
            v_flex()
                .w_full()
                .gap(tokens.spacing.sm)
                .when(index > 0, |this| {
                    this.pt(tokens.spacing.lg)
                        .border_t(extended.stroke.thin)
                        .border_color(extended.colors.hairline)
                })
                .child(
                    h_flex()
                        .gap(tokens.spacing.sm)
                        .items_center()
                        .child(
                            body_text(cx)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(format!("v{}", note.version))),
                        )
                        .children(date.map(|date| meta_text(cx).child(date))),
                )
                .children(markdown)
        }))
}

/// 发布时间（ISO 8601）的日期部分 `YYYY-MM-DD`；不是该格式时为 `None`，标题只显示版本。
fn release_date(published_at: &str) -> Option<&str> {
    let published_at = published_at.trim();
    let date = published_at.get(..10)?;
    let rest = published_at.get(10..)?;
    let digits = date.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    (digits && (rest.is_empty() || rest.starts_with(['T', 't', ' ']))).then_some(date)
}

/// 去掉正文开头与标题重复的版本标题（`## 0.5.7 - 2026-10-15`、`## [0.5.6] - …`、
/// `## v0.4.8 - …`）。只认首个非空行、且标题文字以该版本号开头（其后不是版本号字符）；
/// 其它开头（如 `## 问题修复`、别的版本）原样保留。
fn strip_version_heading<'a>(body: &'a str, version: &str) -> &'a str {
    let body = body.trim_start();
    let version = version.trim().trim_start_matches(['v', 'V']);
    let (first, rest) = body.split_once('\n').unwrap_or((body, ""));
    let Some(title) = atx_heading_text(first.trim_end()) else {
        return body;
    };
    let title = title.trim_start_matches('[').trim_start_matches(['v', 'V']);
    match title.strip_prefix(version) {
        Some(after)
            if !version.is_empty()
                && after.chars().next().is_none_or(|next| {
                    !(next.is_alphanumeric() || matches!(next, '.' | '-' | '+' | '_'))
                }) =>
        {
            rest.trim_start()
        }
        _ => body,
    }
}

/// ATX 标题（1–6 个 `#` 后接空白或行尾）的标题文字。
fn atx_heading_text(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let level = line.len() - text.len();
    ((1..=6).contains(&level) && (text.is_empty() || text.starts_with([' ', '\t'])))
        .then(|| text.trim())
}

fn localized_release_body<'a>(body: &'a str, locale: &str) -> &'a str {
    let language = locale
        .trim()
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or("en");
    let chinese = language.eq_ignore_ascii_case("zh");
    let mut sections = [None, None];
    let mut previous = None;
    let mut cursor = 0;
    while let Some(offset) = body[cursor..].find("<!--") {
        let start = cursor + offset;
        let content_start = start + "<!--".len();
        let Some(offset) = body[content_start..].find("-->") else {
            break;
        };
        let content_end = content_start + offset;
        cursor = content_end + "-->".len();
        let index = match body[content_start..content_end].trim() {
            "fluxdown:lang:zh" => 0,
            "fluxdown:lang:en" => 1,
            _ => continue,
        };
        if let Some((index, section_start)) = previous {
            sections[index] = Some(body[section_start..start].trim());
        }
        previous = Some((index, cursor));
    }
    if let Some((index, section_start)) = previous {
        sections[index] = Some(body[section_start..].trim());
    }
    sections[usize::from(!chinese)]
        .or(sections[0])
        .or(sections[1])
        .unwrap_or(body)
}

fn logs_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    const LOG_LEVEL_PREF: &str = "diagnostics.log_level";
    let size = ctx
        .daemon_number("log_max_size_mb")
        .unit(fluxdown_ui_components::size_units::labels()[2]);
    let mut section = SettingsSection::new()
        .title(ctx.t("logExport"))
        .subtitle(ctx.t("logExportDesc"));
    if ctx.store.read(cx).pref(LOG_LEVEL_PREF).is_some() {
        let options = [
            ("auto", "diagnosticsLogLevelAuto"),
            ("debug", "diagnosticsLogLevelDebug"),
            ("info", "diagnosticsLogLevelInfo"),
            ("warn", "diagnosticsLogLevelWarn"),
            ("error", "diagnosticsLogLevelError"),
        ]
        .into_iter()
        .map(|(value, label)| (SharedString::from(value), ctx.t(label)))
        .collect();
        section = section.row(ctx.item(
            "diagnosticsLogLevel",
            Some("diagnosticsLogLevelDesc"),
            ctx.pref_dropdown(LOG_LEVEL_PREF, "auto", options),
        ));
    }
    section
        .row(ctx.item("logMaxSize", Some("logMaxSizeDesc"), size))
        .row(ctx.item("logExportButton", None, export_control(ctx)))
}

fn export_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let export = ctx.t("logExportButton");
    let open = ctx.t("doctorActionOpenLogDir");
    Control::custom(move |disabled, _key, _window, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        let busy = store.read(cx).is_busy("logExport");
        let opening = store.read(cx).is_busy_tagged("logExport", "openLogDir");
        let exporting = store.read(cx).is_busy_tagged("logExport", "exportLogs");
        let export_store = store.clone();
        let open_store = store.clone();
        h_flex()
            .gap(tokens.spacing.sm)
            .child(
                loading_button(
                    "about-open-log-dir",
                    open.clone(),
                    ButtonVariant::Secondary,
                    opening,
                    cx,
                )
                .disabled(disabled || opening)
                .on_click(move |_, _, cx| {
                    open_store.update(cx, |store, cx| {
                        store.call_with(
                            "logExport",
                            method::AGENT_DIAGNOSTICS_LOG_PATHS,
                            json!({}),
                            cx,
                            |store, result, cx| {
                                if let Ok(value) = result
                                    && let Some(dir) = value
                                        .get("agentLogDir")
                                        .and_then(serde_json::Value::as_str)
                                        .filter(|dir| !dir.is_empty())
                                {
                                    store.call_simple(
                                        "logExport",
                                        method::AGENT_PLATFORM_OPEN_PATH,
                                        json!({ "path": dir, "reveal": false }),
                                        None,
                                        cx,
                                    );
                                    store.tag_busy("logExport", "openLogDir");
                                }
                            },
                        );
                        store.tag_busy("logExport", "openLogDir");
                    });
                }),
            )
            .child(
                loading_button(
                    "about-export-logs",
                    export.clone(),
                    ButtonVariant::Primary,
                    exporting,
                    cx,
                )
                .disabled(disabled || busy)
                .on_click(move |_, _, cx| {
                    let store = export_store.clone();
                    let receiver =
                        cx.prompt_for_new_path(&std::env::temp_dir(), Some("fluxdown-logs.zip"));
                    cx.spawn(async move |cx| {
                        if let Ok(Ok(Some(path))) = receiver.await {
                            let target = path.display().to_string();
                            store.update(cx, |store, cx| {
                                store.call_simple(
                                    "logExport",
                                    method::AGENT_DIAGNOSTICS_EXPORT_LOGS,
                                    json!({ "targetPath": target }),
                                    Some("logExportSuccessNotice"),
                                    cx,
                                );
                                store.tag_busy("logExport", "exportLogs");
                            });
                        }
                    })
                    .detach();
                }),
            )
    })
}

fn links_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new().row(link_item(
        ctx,
        "donateTitle",
        &[("donateButton", DONATE), ("officialWebsite", WEBSITE)],
    ))
}

/// 浏览器扩展：每个浏览器一行（安装状态 + 一键安装 + 前往商店）。进入时按需检测；每次打开设置
/// 窗口重新放行一次（扩展可能已在浏览器里启用 / 移除），旧结果保留到新结果到达。断线只读时
/// 不发，失败后本轮不再重发。
fn browser_extension_section(ctx: &SectionContext, cx: &mut App) -> SettingsSection {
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
    let section = BrowserKind::ALL.into_iter().fold(
        SettingsSection::new()
            .title(ctx.t("extensionCardTitle"))
            .subtitle(ctx.t("browserExtensionInstallDesc")),
        |section, kind| {
            let entry = status
                .as_ref()
                .and_then(|status| status.browsers.iter().find(|entry| entry.browser == kind));
            section.row(browser_extension_row(ctx, kind, entry))
        },
    );
    section.row(ctx.item(
        "browserExtensionRefresh",
        Some("browserExtensionRefreshDesc"),
        browser_extension_refresh_control(ctx),
    ))
}

/// 在浏览器里启用 / 移除扩展后无需重开设置：手动重新检测。
fn browser_extension_refresh_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let label = ctx.t("browserExtensionRefreshButton");
    Control::custom(move |disabled, _key, _window, cx: &mut App| {
        let (checking, read_only) = {
            let store = store.read(cx);
            (store.is_busy(BROWSER_EXTENSION_LOAD), store.is_read_only())
        };
        let refresh_store = store.clone();
        loading_button(
            "about-ext-refresh",
            label.clone(),
            ButtonVariant::Secondary,
            checking,
            cx,
        )
        .disabled(disabled || checking || read_only)
        .on_click(move |_, _, cx| {
            refresh_store.update(cx, |store, cx| store.load_browser_extensions(cx));
        })
    })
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
                        SharedString::from(format!("about-ext-store-{}", kind.as_str())),
                        store_label.clone(),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .on_click(move |_, _, cx| cx.open_url(store_url)),
                )
                .child(
                    loading_button(
                        SharedString::from(format!("about-ext-install-{}", kind.as_str())),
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
    .keywords(["extensionCardTitle".to_owned(), kind.label().to_owned()]);
    if let Some((key, version)) = browser_extension_state(entry) {
        let text = match version {
            Some(version) => ctx.translator.text_with(key, &[("version", version)]),
            None => ctx.translator.text(key).to_owned(),
        };
        row = row.description(text);
    }
    row
}

/// 推荐软件：每项图标 + 名称 + 简介 + 官网按钮；标题行的关闭按钮写设备本地偏好后整块不再显示。
/// `apps` 为当前平台可见项的下标，调用方保证非空。
fn recommended_section(ctx: &SectionContext, apps: &[usize]) -> SettingsSection {
    let visit = ctx.t("aboutRecommendVisit");
    let hide = ctx.t("aboutRecommendHide");
    let store = ctx.store();
    let section = SettingsSection::new()
        .title(ctx.t("aboutRecommendedApps"))
        .action(move |cx: &mut App| {
            let store = store.clone();
            let icon_size = active_theme(cx).extended().icon.md;
            let tip = hide.clone();
            icon_button(
                "about-recommend-hide",
                hide.clone(),
                Icon::new(FluxIcon::X).size(icon_size),
                ButtonVariant::Ghost,
                cx,
            )
            .tooltip(move |window, cx| tooltip_view(tip.clone(), window, cx))
            .on_click(move |_, _, cx| {
                store.update(cx, |store, cx| {
                    store.set_pref_bool(HIDE_RECOMMENDED_PREF, true, cx)
                });
            })
            .into_any_element()
        });
    apps.iter().fold(section, |section, &index| {
        let (Some(app), Some(logo)) = (RECOMMENDED_APPS.get(index), RECOMMENDED_LOGOS.get(index))
        else {
            return section;
        };
        section.row(recommended_row(ctx, app, logo.clone(), visit.clone()))
    })
}

fn recommended_row(
    ctx: &SectionContext,
    app: &'static RecommendedApp,
    logo: Arc<Image>,
    visit: SharedString,
) -> SettingsRow {
    let name = ctx.t(app.name_key);
    let desc = ctx.t(app.desc_key);
    let url = app.url;
    SettingsRow::custom(move |_, _, _, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(tokens.spacing.md)
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(tokens.spacing.md)
                    .child(img(logo.clone()).w(px(32.)).h(px(28.)))
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(body_text(cx).child(name.clone()))
                            .child(meta_text(cx).child(desc.clone())),
                    ),
            )
            .child(
                button(
                    SharedString::from(format!("about-recommend-{}", app.id)),
                    visit.clone(),
                    ButtonVariant::Secondary,
                    cx,
                )
                .on_click(move |_, _, cx| cx.open_url(url)),
            )
            .into_any_element()
    })
    .keywords(["aboutRecommendedApps".to_owned(), app.name_key.to_owned()])
}

/// 第三方数据 / 素材署名：对端国家来自 DB-IP lite（CC BY 4.0，要求署名并链接），旗帜为 flag-icons（MIT）。
/// 两者都是专有名词署名行，按原文显示，不走翻译（`link_item` 对非目录键回落为键名本身）。
fn open_source_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new()
        .title(ctx.t("mobileOpenSource"))
        .row(link_item(
            ctx,
            "IP Geolocation by DB-IP",
            &[("db-ip.com", DB_IP)],
        ))
        .row(link_item(
            ctx,
            "flag-icons (MIT)",
            &[("GitHub", FLAG_ICONS)],
        ))
}

fn link_item(
    ctx: &SectionContext,
    title_key: &str,
    links: &[(&'static str, &'static str)],
) -> SettingsRow {
    let links: Vec<(SharedString, &'static str)> = links
        .iter()
        .map(|(label, url)| {
            let text = ctx.translator.text(label);
            (SharedString::from(text.to_owned()), *url)
        })
        .collect();
    let title = ctx.t(title_key);
    SettingsRow::custom(move |_, _, _, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(tokens.spacing.md)
            .child(body_text(cx).child(title.clone()))
            .child(
                h_flex()
                    .gap(tokens.spacing.sm)
                    .children(links.iter().map(|(label, url)| {
                        let url = *url;
                        button(
                            SharedString::from(format!("about-link-{url}")),
                            label.clone(),
                            ButtonVariant::Secondary,
                            cx,
                        )
                        .on_click(move |_, _, cx| cx.open_url(url))
                    })),
            )
            .into_any_element()
    })
    .keywords([title_key.to_owned()])
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::browser_extension::{BrowserExtensionEntryDto, BrowserKind};

    use fluxdown_ui_components::ButtonVariant;

    use super::{
        ExtensionAction, RECOMMENDED_APPS, browser_extension_action,
        browser_extension_install_variant, browser_extension_state, localized_release_body,
        recommended_for, release_date, strip_version_heading,
    };

    #[test]
    fn recommended_apps_follow_platform() {
        let windows: Vec<&str> = recommended_for("windows")
            .into_iter()
            .map(|index| RECOMMENDED_APPS[index].id)
            .collect();
        assert_eq!(windows, ["guohe-view"]);
        assert!(recommended_for("macos").is_empty());
        assert!(recommended_for("linux").is_empty());
    }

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

    #[test]
    fn release_notes_follow_ui_language() {
        let body = "前言\n<!-- fluxdown:lang:zh -->\n## 问题修复\n- 修复下载\n\
                    <!-- fluxdown:lang:en -->\n## Bug Fixes\n- Fix downloads\n";
        for locale in ["zh", "zh_CN", "zh-Hans-CN", "zh-Hant-TW", "ZH_hk"] {
            assert_eq!(
                localized_release_body(body, locale),
                "## 问题修复\n- 修复下载"
            );
        }
        for locale in ["en", "en-US", "fr_FR", "ja", ""] {
            assert_eq!(
                localized_release_body(body, locale),
                "## Bug Fixes\n- Fix downloads"
            );
        }
    }

    #[test]
    fn release_notes_handle_marker_order_and_whitespace() {
        let body = "<!--fluxdown:lang:en-->\r\nEnglish\r\n\
                    <!--\tfluxdown:lang:zh\n-->\r\n中文\r\n";
        assert_eq!(localized_release_body(body, "en"), "English");
        assert_eq!(localized_release_body(body, "zh"), "中文");
    }

    #[test]
    fn release_notes_preserve_legacy_and_use_available_translation() {
        let legacy = "## 旧版本\nUntranslated notes\n<!-- unrelated -->";
        assert_eq!(localized_release_body(legacy, "zh"), legacy);
        assert_eq!(localized_release_body(legacy, "en"), legacy);
        let chinese = "<!-- fluxdown:lang:zh -->\n中文";
        assert_eq!(localized_release_body(chinese, "en"), "中文");
        let english = "<!-- fluxdown:lang:en -->\nEnglish";
        assert_eq!(localized_release_body(english, "zh"), "English");
    }

    #[test]
    fn release_notes_drop_the_heading_that_repeats_the_version() {
        let body = "## 0.5.7 - 2026-10-15\n\n### 🚀 新功能\n- 批量导入";
        assert_eq!(
            strip_version_heading(body, "0.5.7"),
            "### 🚀 新功能\n- 批量导入"
        );
        // 已发布说明里出现过的标题写法都按同一版本识别。
        for heading in [
            "## [0.5.6] - 2026-10-12",
            "## v0.5.6 - 2026-10-12",
            "# 0.5.6",
        ] {
            let body = format!("{heading}\r\n\r\n- fix\r\n");
            assert_eq!(
                strip_version_heading(&body, "0.5.6"),
                "- fix\r\n",
                "{heading}"
            );
            assert_eq!(
                strip_version_heading(&body, "v0.5.6"),
                "- fix\r\n",
                "{heading}"
            );
        }
        assert_eq!(strip_version_heading("\n  ## 0.5.7\n", "0.5.7"), "");
    }

    #[test]
    fn release_notes_keep_headings_of_other_versions_and_sections() {
        for (body, version) in [
            ("## 0.5.10 - 2026-11-01\n- a", "0.5.1"),
            ("## 0.5.7-rc.1 - 2026-10-14\n- a", "0.5.7"),
            ("## 问题修复\n- a", "0.5.7"),
            ("##0.5.7\n- a", "0.5.7"),
            ("####### 0.5.7\n- a", "0.5.7"),
            ("- 0.5.7 修复\n## 0.5.7", "0.5.7"),
            ("## 0.5.7\n- a", ""),
        ] {
            assert_eq!(
                strip_version_heading(body, version),
                body,
                "{body:?} / {version}"
            );
        }
    }

    #[test]
    fn release_dates_take_the_calendar_day_of_iso_timestamps() {
        assert_eq!(release_date("2026-10-15T06:14:16Z"), Some("2026-10-15"));
        assert_eq!(release_date(" 2026-10-15 "), Some("2026-10-15"));
        assert_eq!(release_date("2026-10-15 06:14:16"), Some("2026-10-15"));
        for invalid in [
            "",
            "2026-10",
            "2026/10/15T00:00:00Z",
            "2026-10-150",
            "十月十五日之后",
        ] {
            assert_eq!(release_date(invalid), None, "{invalid}");
        }
    }
}
