//! 通用：启动与托盘、系统集成、侧边栏与活动栏可见性。

use fluxdown_protocol::capture_link::OpenAssociation;
use fluxdown_protocol::{ShellStatusDto, TrayUnavailableReason};
use fluxdown_ui_components::FluxIcon;
use gpui::App;

use super::SectionContext;
use crate::ActivityBarToggle;
use crate::ui::{Control, SettingsPage, SettingsSection};

pub(crate) fn page(
    ctx: &SectionContext,
    activity_bar: &[ActivityBarToggle],
    cx: &mut App,
) -> SettingsPage {
    // 首次进入拉取系统集成状态（自启 / 文件关联 / URL scheme）。断线只读时不发；失败后
    // 本轮不再重发，重连 / 新快照后重新放行。
    let store = ctx.store.read(cx);
    if store.integration().is_none()
        && !store.is_read_only()
        && !store.in_flight("integration")
        && !store.load_attempted("integration")
        && ctx
            .store
            .update(cx, |store, _| store.begin_load("integration"))
    {
        ctx.store.update(cx, |store, cx| store.load_integration(cx));
    }

    let page = SettingsPage::new(
        "general",
        ctx.t("settingsCatGeneral"),
        ctx.t("settingsCatGeneralDesc"),
        FluxIcon::Settings,
    );
    let mut sections = vec![startup_section(ctx, cx), system_section(ctx, cx)];
    // macOS 应用菜单恒在系统菜单栏，开关只对 Windows / Linux 标题栏菜单栏有意义。
    if !cfg!(target_os = "macos") {
        sections.push(title_bar_section(ctx));
    }
    sections.extend([
        sidebar_section(ctx),
        task_list_section(ctx),
        activity_bar_section(ctx, activity_bar),
    ]);
    page.sections(sections)
}

/// 设备本地偏好 `ui.hide_task_source`（缺省关，不进同步目录；GPUI 与 Web 共用）：下载列表 /
/// 详情副标题不展示来源站点。与下载能力的 `HIDE_TASK_SOURCE_PREF` 同名（设置能力不依赖下载能力）。
const HIDE_TASK_SOURCE_PREF: &str = "ui.hide_task_source";

/// 标题栏应用菜单栏显隐：设备本地偏好 `ui.show_menu_bar`（不进同步目录，缺省隐藏），
/// 由 app 投影到 shell。
fn title_bar_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new()
        .title(ctx.t("settingsGroupInterface"))
        .row(ctx.item(
            "showMenuBar",
            Some("showMenuBarDesc"),
            ctx.pref_switch("ui.show_menu_bar", false),
        ))
}

fn startup_section(ctx: &SectionContext, cx: &mut App) -> SettingsSection {
    // 托盘由 agent 承载：可用性在运行期探测（Linux 取决于 StatusNotifier 宿主与 appindicator）。
    let store = ctx.store.read(cx);
    let shell = store.shell().clone();
    let autostart_supported = !store.is_read_only()
        && store
            .integration()
            .is_some_and(|dto| dto.autostart_supported);
    let section = SettingsSection::new()
        .title(ctx.t("settingsGroupStartupTray"))
        .row(
            ctx.item(
                "autoStartup",
                Some("autoStartupDesc"),
                autostart_switch(ctx),
            )
            .disabled(!autostart_supported),
        )
        .row(
            ctx.item(
                "closeToTray",
                Some(tray_desc(&shell, "closeToTrayDesc")),
                ctx.pref_switch("close_to_tray", true),
            )
            .disabled(!shell.tray_available),
        )
        .row(
            ctx.item(
                "startMinimizedToTray",
                Some(tray_desc(&shell, "startMinimizedToTrayDesc")),
                ctx.pref_switch("start_minimized_to_tray", false),
            )
            .disabled(!shell.tray_available),
        );
    if cfg!(windows) {
        section.row(
            ctx.item(
                "trayDownloadStatus",
                Some("trayDownloadStatusDesc"),
                ctx.pref_switch("desktop.tray_download_status", true),
            )
            .disabled(!shell.tray_available),
        )
    } else {
        section
    }
}

/// 托盘不可用时用原因替换说明文案，告诉用户关闭窗口后会发生什么。
fn tray_desc(shell: &ShellStatusDto, key: &'static str) -> &'static str {
    match shell.tray_unavailable_reason {
        None => key,
        Some(TrayUnavailableReason::NotBuilt) => "trayUnavailableNotBuilt",
        Some(TrayUnavailableReason::NoDisplay) => "trayUnavailableNoDisplay",
        Some(TrayUnavailableReason::NoHost) => "trayUnavailableNoHost",
        Some(TrayUnavailableReason::InitFailed) => "trayUnavailableInitFailed",
    }
}

fn system_section(ctx: &SectionContext, cx: &mut App) -> SettingsSection {
    let watching = ctx
        .store
        .read(cx)
        .pref_bool("general.clipboard_watch", false);
    SettingsSection::new()
        .title(ctx.t("settingsGroupSystem"))
        .row(ctx.item(
            "clipboardWatch",
            Some("clipboardWatchDesc"),
            ctx.pref_switch("general.clipboard_watch", false),
        ))
        .row(
            ctx.item(
                "clipboardWatchProbe",
                Some("clipboardWatchProbeDesc"),
                ctx.pref_switch("general.clipboard_watch_probe", true),
            )
            .disabled(!watching),
        )
        .row(
            ctx.item(
                "clipboardWatchExtensions",
                Some("clipboardWatchExtensionsDesc"),
                ctx.pref_input("general.clipboard_watch_extensions", ""),
            )
            .disabled(!watching),
        )
        .row(
            ctx.item(
                "torrentFileAssociation",
                Some("torrentFileAssociationDesc"),
                association_switch(ctx, OpenAssociation::Torrent),
            )
            .disabled(!association_supported(ctx, OpenAssociation::Torrent, cx)),
        )
        .row(
            ctx.item(
                "magnetLinkAssociation",
                Some("magnetLinkAssociationDesc"),
                association_switch(ctx, OpenAssociation::Magnet),
            )
            .disabled(!association_supported(ctx, OpenAssociation::Magnet, cx)),
        )
        .row(
            ctx.item(
                "ed2kLinkAssociation",
                Some("ed2kLinkAssociationDesc"),
                association_switch(ctx, OpenAssociation::Ed2k),
            )
            .disabled(!association_supported(ctx, OpenAssociation::Ed2k, cx)),
        )
        .row(ctx.item(
            "keepAwakeWhileDownloading",
            Some("keepAwakeWhileDownloadingDesc"),
            ctx.pref_switch("download.keep_awake", false),
        ))
        .row(ctx.item(
            "analyticsEnabled",
            Some("analyticsEnabledDesc"),
            ctx.pref_switch("analytics_enabled", true),
        ))
}

fn sidebar_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new()
        .title(ctx.t("sidebarVisibility"))
        .subtitle(ctx.t("sidebarVisibilityDesc"))
        .row(ctx.item(
            "showSidebarStatus",
            Some("showSidebarStatusDesc"),
            ctx.pref_switch("ui.show_sidebar_status", true),
        ))
        .row(ctx.item(
            "showSidebarQueues",
            Some("showSidebarQueuesDesc"),
            ctx.pref_switch("ui.show_sidebar_queues", true),
        ))
        .row(ctx.item(
            "showSidebarCategory",
            Some("showSidebarCategoryNestedDesc"),
            ctx.pref_switch("ui.show_sidebar_category", true),
        ))
        .row(ctx.item(
            "showSidebarDevice",
            Some("showSidebarDeviceDesc"),
            show_sidebar_device_field(ctx),
        ))
}

fn task_list_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new()
        .title(ctx.t("taskListDisplay"))
        .row(ctx.item(
            "hideTaskSource",
            Some("hideTaskSourceDesc"),
            ctx.pref_switch(HIDE_TASK_SOURCE_PREF, false),
        ))
}

/// `ui.show_sidebar_devices` 三态：未设置 = 有其他设备（云账号其他设备 / 已配对设备）时
/// 自动显示，与侧栏的判定一致。开关显示有效值。
///
/// 该键不在云同步目录内：写入走设备本地路径（`sync:false`），隐藏设备区只影响本机。
fn show_sidebar_device_field(ctx: &SectionContext) -> Control {
    let get = ctx.store();
    let set = ctx.store();
    Control::switch(
        move |cx: &App| {
            let store = get.read(cx);
            store
                .pref("ui.show_sidebar_devices")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or_else(|| store.has_other_devices())
        },
        move |value, cx: &mut App| {
            set.update(cx, |store, cx| {
                store.set_pref_bool("ui.show_sidebar_devices", value, cx)
            });
        },
    )
}

/// 本地 chrome 布局偏好键（与 `crates/app/src/chrome_layout.rs::CHROME_LAYOUT_PREF` 同名）。
const CHROME_LAYOUT_PREF: &str = "ui.chrome_layout";

/// 判断本地 `ui.chrome_layout` 的 `hidden` 列表是否包含指定条目 id。
fn chrome_layout_is_hidden(value: Option<&serde_json::Value>, layout_id: &str) -> bool {
    value
        .and_then(|v| v.get("hidden"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(layout_id)))
}

/// 原地更新本地 `ui.chrome_layout` 中的 `hidden` 列表，保留其余区域摆放；空则移除 `hidden` 键。
fn chrome_layout_with_hidden(
    current: Option<&serde_json::Value>,
    layout_id: &str,
    hidden: bool,
) -> serde_json::Value {
    let mut object = current
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut list: Vec<serde_json::Value> = object
        .get("hidden")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    if hidden {
        if !list.iter().any(|item| item.as_str() == Some(layout_id)) {
            list.push(serde_json::Value::String(layout_id.to_owned()));
        }
    } else {
        list.retain(|item| item.as_str() != Some(layout_id));
    }
    if list.is_empty() {
        object.remove("hidden");
    } else {
        object.insert("hidden".to_owned(), serde_json::Value::Array(list));
    }
    serde_json::Value::Object(object)
}

/// 活动栏开关由 app 的活动栏注册表与插件动态贡献派生：注册了入口即自动出现在这里。
fn activity_bar_section(ctx: &SectionContext, toggles: &[ActivityBarToggle]) -> SettingsSection {
    toggles.iter().fold(
        SettingsSection::new()
            .title(ctx.t("activityBarSection"))
            .subtitle(ctx.t("activityBarSectionDesc")),
        |section, toggle| match toggle {
            ActivityBarToggle::Pref {
                pref_key,
                title_key,
                desc_key,
            } => section.row(ctx.item(title_key, Some(desc_key), ctx.pref_switch(pref_key, true))),
            ActivityBarToggle::Plugin {
                layout_id,
                title,
                plugin_name,
            } => {
                let get_store = ctx.store();
                let set_store = ctx.store();
                let get_id = layout_id.clone();
                let set_id = layout_id.clone();
                let control = Control::switch(
                    move |cx: &App| {
                        !chrome_layout_is_hidden(
                            get_store.read(cx).pref(CHROME_LAYOUT_PREF),
                            &get_id,
                        )
                    },
                    move |visible, cx: &mut App| {
                        set_store.update(cx, |store, cx| {
                            let next = chrome_layout_with_hidden(
                                store.pref(CHROME_LAYOUT_PREF),
                                &set_id,
                                !visible,
                            );
                            store.set_pref(CHROME_LAYOUT_PREF, next, cx);
                        });
                    },
                );
                let mut row = crate::ui::SettingsRow::new(title.clone(), control);
                if !plugin_name.is_empty() {
                    row = row.description(plugin_name.clone());
                }
                section.row(row)
            }
        },
    )
}

/// 开机自启开关：值来自 agent 探测结果，切换即调用 agent 注册 / 注销。
fn autostart_switch(ctx: &SectionContext) -> Control {
    let get = ctx.store();
    let set = ctx.store();
    Control::switch(
        move |cx: &App| {
            get.read(cx)
                .integration()
                .is_some_and(|dto| dto.autostart_enabled)
        },
        move |value, cx: &mut App| set.update(cx, |store, cx| store.set_autostart(value, cx)),
    )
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

#[cfg(test)]
mod tests {
    #[test]
    fn plugin_chrome_hidden_round_trip_preserves_zones_and_other_hidden() {
        let id = "plugin:demo@x:dash";
        assert!(!super::chrome_layout_is_hidden(None, id));

        let created = super::chrome_layout_with_hidden(None, id, true);
        assert_eq!(created, serde_json::json!({ "hidden": [id] }));
        assert!(super::chrome_layout_is_hidden(Some(&created), id));
        // 重复隐藏不产生重复项。
        assert_eq!(
            super::chrome_layout_with_hidden(Some(&created), id, true),
            created
        );

        let existing = serde_json::json!({
            "railTop": ["downloads", id],
            "hidden": ["diskFree"],
        });
        let added = super::chrome_layout_with_hidden(Some(&existing), id, true);
        assert_eq!(
            added,
            serde_json::json!({
                "railTop": ["downloads", id],
                "hidden": ["diskFree", id],
            })
        );
        let removed = super::chrome_layout_with_hidden(Some(&added), id, false);
        assert_eq!(removed, existing);

        // 移除最后一项时删掉 `hidden` 键。
        let cleared = super::chrome_layout_with_hidden(Some(&created), id, false);
        assert_eq!(cleared, serde_json::json!({}));
    }
}
