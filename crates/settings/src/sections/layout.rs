//! 外观 → 界面布局：标题栏菜单、侧边栏分组、下载列表信息与功能入口的显隐。

use gpui::App;

use super::SectionContext;
use crate::ActivityBarToggle;
use crate::ui::{Control, SettingsRow, SettingsSection, SettingsTab};

/// 设备本地偏好 `ui.hide_task_source`（缺省关，不进同步目录；GPUI 与 Web 共用）：下载列表 /
/// 详情副标题不展示来源站点。与下载能力的 `HIDE_TASK_SOURCE_PREF` 同名（设置能力不依赖下载能力）。
const HIDE_TASK_SOURCE_PREF: &str = "ui.hide_task_source";

pub(super) fn tab(
    ctx: &SectionContext,
    id: &'static str,
    activity_bar: &[ActivityBarToggle],
) -> SettingsTab {
    let tab = ctx.subtab(id, "Layout");
    // macOS 应用菜单恒在系统菜单栏，开关只对 Windows / Linux 标题栏菜单栏有意义。
    let tab = if cfg!(target_os = "macos") {
        tab
    } else {
        tab.section(
            ctx.section("TitleBar")
                .row(ctx.setting("ShowMenuBar", ctx.pref_switch("ui.show_menu_bar", false))),
        )
    };
    tab.sections([
        sidebar_section(ctx),
        ctx.section("TaskList")
            .row(ctx.setting("HideTaskSource", show_task_source_field(ctx))),
        activity_bar_section(ctx, activity_bar),
    ])
}

fn sidebar_section(ctx: &SectionContext) -> SettingsSection {
    ctx.section("Sidebar")
        .row(ctx.setting(
            "ShowSidebarStatus",
            ctx.pref_switch("ui.show_sidebar_status", true),
        ))
        .row(ctx.setting(
            "ShowSidebarCategory",
            ctx.pref_switch("ui.show_sidebar_category", true),
        ))
        .row(ctx.setting(
            "ShowSidebarQueues",
            ctx.pref_switch("ui.show_sidebar_queues", true),
        ))
        .row(ctx.setting("ShowSidebarDevice", show_sidebar_device_field(ctx)))
}

/// 偏好存的是「隐藏」，界面按「显示」呈现。
fn show_task_source_field(ctx: &SectionContext) -> Control {
    let get = ctx.store();
    let set = ctx.store();
    Control::switch(
        move |cx: &App| !get.read(cx).pref_bool(HIDE_TASK_SOURCE_PREF, false),
        move |shown, cx: &mut App| {
            set.update(cx, |store, cx| {
                store.set_pref_bool(HIDE_TASK_SOURCE_PREF, !shown, cx);
            });
        },
    )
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
    toggles
        .iter()
        .fold(ctx.section("Entries"), |section, toggle| match toggle {
            ActivityBarToggle::Pref {
                pref_key,
                title_key,
            } => section.row(SettingsRow::new(
                ctx.t(title_key),
                ctx.pref_switch(pref_key, true),
            )),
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
                let mut row = SettingsRow::new(title.clone(), control);
                if !plugin_name.is_empty() {
                    row = row.description(plugin_name.clone());
                }
                section.row(row)
            }
        })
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
