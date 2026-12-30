//! 保存位置：默认文件夹、历史文件夹、分类与设备规则、重名处理。

use fluxdown_ui_components::{ButtonVariant, FluxIcon, button, tooltip_view};
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::h_flex;

use super::{SectionContext, capture_device_rules, categories};
use crate::ui::{
    Control, NavGroup, SettingsPage, SettingsSection, WIDE_CONTROL_WIDTH, body_text, row_button,
};

pub(crate) const PAGE: &str = "files";
const CATEGORIES_TAB: &str = "categories";
const DEVICES_TAB: &str = "devices";

/// 新建下载保存目录历史与分类目录记忆（设备本地偏好，与 `fluxdown_ui_downloads` 的
/// `SAVE_DIR_HISTORY_PREF` / `CATEGORY_SAVE_DIR_HISTORY_PREF` / `SAVE_DIR_HISTORY_ENABLED_PREF`
/// 同键）。
const SAVE_DIR_HISTORY_PREF: &str = "download.save_dir_history";
const CATEGORY_SAVE_DIR_HISTORY_PREF: &str = "download.category_save_dir_history";
const SAVE_DIR_HISTORY_ENABLED_PREF: &str = "download.save_dir_history_enabled";
/// 新建下载是否恢复上次「下载到」目标设备（设备本地偏好，与 `fluxdown_ui_downloads` 的
/// `REMEMBER_LAST_TARGET_PREF` 同键；缺省关闭 = 默认本机）。
const REMEMBER_LAST_TARGET_PREF: &str = "download.remember_last_target";

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    let category_count = categories::read_categories(ctx.store.read(cx)).len();
    let rule_count = capture_device_rules::count(ctx.store.read(cx));
    let rules = if rule_count == 0 {
        ctx.t("setValueUnset")
    } else {
        ctx.t_count("setValueRules", rule_count)
    };
    ctx.page(PAGE, NavGroup::Download, "Files", FluxIcon::Folder)
        .sections([
            folder_section(ctx, cx).row(ctx.subpage(
                PAGE,
                CATEGORIES_TAB,
                "Categories",
                ctx.t_count("setValueCount", category_count),
            )),
            super::drop_folder::section(ctx, cx),
            ctx.section("Devices")
                .row(ctx.setting(
                    "RememberLastDownloadTarget",
                    ctx.pref_switch(REMEMBER_LAST_TARGET_PREF, false),
                ))
                .row(ctx.subpage(PAGE, DEVICES_TAB, "DeviceRules", rules)),
            SettingsSection::new().row(ctx.setting(
                "FileExistsBehavior",
                ctx.daemon_enum_dropdown("file_exists_behavior", "fileExists"),
            )),
        ])
        .tab(categories::tab(ctx, CATEGORIES_TAB))
        .tab(capture_device_rules::tab(ctx, DEVICES_TAB, cx))
}

fn folder_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let store = ctx.store.read(cx);
    let enabled = store.pref_bool(SAVE_DIR_HISTORY_ENABLED_PREF, true);
    let folders = store
        .pref(SAVE_DIR_HISTORY_PREF)
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len)
        .max(
            store
                .pref(CATEGORY_SAVE_DIR_HISTORY_PREF)
                .and_then(serde_json::Value::as_object)
                .map_or(0, serde_json::Map::len),
        );
    ctx.section("Folders")
        .width(WIDE_CONTROL_WIDTH)
        .row(ctx.setting("DefaultSaveDir", save_dir_control(ctx)))
        .row(ctx.setting(
            "RememberLastSaveDir",
            ctx.pref_switch("download.remember_last_save_dir", false),
        ))
        .row(
            // 关掉开关后旧记录仍在，清空前「历史记录」保持展开。
            ctx.setting(
                "SaveDirHistory",
                ctx.pref_switch(SAVE_DIR_HISTORY_ENABLED_PREF, true),
            )
            .kids(
                enabled || folders > 0,
                ctx.needs_on("SaveDirHistory"),
                [ctx.setting(
                    "ClearSaveDirHistory",
                    clear_history_control(ctx, folders > 0),
                )
                .description(ctx.t_count("setFolderHistoryCount", folders))],
            ),
        )
}

/// 清空历史文件夹（含分类目录记忆，两个键各写墓碑移除偏好）。
fn clear_history_control(ctx: &SectionContext, has_history: bool) -> Control {
    let store = ctx.store();
    let label = ctx.t("setClear");
    Control::custom(move |disabled, _, _, cx| {
        let store = store.clone();
        row_button(
            "files-clear-save-dir-history",
            label.clone(),
            ButtonVariant::Secondary,
            cx,
        )
        .disabled(disabled || !has_history)
        .on_click(move |_, _, cx| {
            store.update(cx, |store, cx| {
                store.set_pref(SAVE_DIR_HISTORY_PREF, serde_json::Value::Null, cx);
                store.set_pref(CATEGORY_SAVE_DIR_HISTORY_PREF, serde_json::Value::Null, cx);
            });
        })
    })
}

/// 当前目录 + 系统目录选择器；路径过长时中间省略，悬停显示全文。
fn save_dir_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let browse = ctx.t("browse");
    Control::field(move |disabled, key, width, _: &mut Window, cx: &mut App| {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let current = SharedString::from(store.read(cx).daemon_str("default_save_dir"));
        let full = current.clone();
        let pick_store = store.clone();
        h_flex()
            .map(|this| match width {
                Some(width) => this.w(width),
                None => this.w_full(),
            })
            .gap(tokens.spacing.xs)
            .child(
                h_flex()
                    .id(SharedString::from(format!("{key}-path")))
                    .flex_1()
                    .min_w_0()
                    .h(theme.density().control)
                    .px(tokens.spacing.sm)
                    .rounded(theme.components().button_radius)
                    .bg(theme.extended().colors.nav_hover)
                    .when(!current.is_empty(), |this| {
                        this.tooltip(move |window, cx| tooltip_view(full.clone(), window, cx))
                    })
                    .child(
                        div().flex_1().min_w_0().child(
                            body_text(cx)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis_middle()
                                .child(current),
                        ),
                    ),
            )
            .child(
                button(
                    "files-pick-save-dir",
                    browse.clone(),
                    ButtonVariant::Secondary,
                    cx,
                )
                .flex_none()
                .on_click(move |_, _, cx| {
                    let store = pick_store.clone();
                    let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: None,
                    });
                    cx.spawn(async move |cx| {
                        if let Ok(Ok(Some(paths))) = receiver.await
                            && let Some(path) = paths.first()
                        {
                            let text = path.display().to_string();
                            store.update(cx, |store, cx| {
                                store.set_daemon("default_save_dir", text, cx);
                            });
                        }
                    })
                    .detach();
                })
                .disabled(disabled),
            )
    })
}
