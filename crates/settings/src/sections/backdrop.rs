//! 外观 → 窗口背景：窗口不透明度、系统模糊、背景图片与图片模糊。
//!
//! 四个偏好都是设备本地键（不进云同步目录），控件只写偏好；生效由 app 的偏好投影完成
//! （不透明度 / 模糊 / 图片解码见 `fluxdown_ui_theme::backdrop`）。显示与禁用态直接读设置存储的
//! 偏好视图（含未回执的本地编辑），与偏好投影同源。

use fluxdown_ui_components::{ButtonVariant, toast, tooltip_view};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{
    BACKDROP_BLUR_KEY, BACKDROP_DEFAULT_IMAGE_OPACITY, BACKDROP_IMAGE_BLUR_KEY,
    BACKDROP_IMAGE_BLUR_MAX, BACKDROP_IMAGE_KEY, BACKDROP_OPACITY_KEY, BACKDROP_OPACITY_MIN,
    BACKDROP_OPACITY_STEPS, BackdropPreferences, active_theme, backdrop_image,
};
use gpui::{
    AnyWindowHandle, App, Entity, InteractiveElement as _, ParentElement as _, PathPromptOptions,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{WindowExt as _, h_flex, v_flex};
use serde_json::Value;

use super::SectionContext;
use crate::store::SettingsStore;
use crate::ui::{Control, SettingsSection, SettingsTab, meta_text, row_button};

/// 背景图片文件名文字的最大宽度档位（超出省略，完整路径在悬浮提示里）。
const FILE_NAME_MAX_WIDTH: f32 = 180.;

/// 图片模糊的预设档位（px）与文案键；其余已存值按原值 `N px` 追加为额外选项。
const IMAGE_BLUR_PRESETS: [(u8, &str); 4] = [
    (0, "backdropImageBlurOff"),
    (4, "backdropImageBlurLight"),
    (10, "backdropImageBlurMedium"),
    (24, "backdropImageBlurStrong"),
];

pub(super) fn tab(ctx: &SectionContext, id: &'static str, cx: &App) -> SettingsTab {
    let prefs = current(ctx.store, cx);
    let keywords = ctx.t("searchKeywordsBackdrop");
    ctx.subtab(id, "Backdrop").sections([
        SettingsSection::new().row(
            // 模糊只在窗口半透明时可见；它作用于所有窗口，背景图片只让主窗口忽略它。
            ctx.setting("BackdropOpacity", opacity_field(ctx, prefs.opacity))
                .keywords([keywords.clone()])
                .kids(
                    prefs.is_translucent(),
                    ctx.t("setBackdropNeedsTranslucent"),
                    [ctx.setting("BackdropBlur", blur_field(ctx))],
                ),
        ),
        ctx.section("BackdropImage").row(
            ctx.setting("BackdropImage", image_field(ctx))
                .keywords([keywords])
                .kids(
                    prefs.image.is_some(),
                    ctx.t("setBackdropNeedsImage"),
                    [ctx.setting("BackdropImageBlur", image_blur_field(ctx, prefs.image_blur))],
                ),
        ),
    ])
}

/// 入口行显示的当前值：不透明度，不透明时为「不透明」。
pub(super) fn summary(ctx: &SectionContext, cx: &App) -> SharedString {
    let prefs = current(ctx.store, cx);
    if prefs.is_translucent() {
        SharedString::from(format!("{}%", prefs.opacity))
    } else {
        ctx.t("setBackdropOpaque")
    }
}

/// 设置存储里的偏好视图解析出的背景偏好。
fn current(store: &Entity<SettingsStore>, cx: &App) -> BackdropPreferences {
    BackdropPreferences::from_values(store.read(cx).preferences())
}

/// 预设档位里没有的已存值作为额外选项并入（按数值排序），避免下拉显示成空白或被悄悄改写。
fn with_stored_option(
    mut options: Vec<(u8, SharedString)>,
    stored: u8,
    label: impl FnOnce(u8) -> SharedString,
) -> Vec<(SharedString, SharedString)> {
    if options.iter().all(|(value, _)| *value != stored) {
        options.push((stored, label(stored)));
        options.sort_by_key(|(value, _)| *value);
    }
    options
        .into_iter()
        .map(|(value, text)| (SharedString::from(value.to_string()), text))
        .collect()
}

fn opacity_field(ctx: &SectionContext, stored: u8) -> Control {
    let options = with_stored_option(
        BACKDROP_OPACITY_STEPS
            .iter()
            .map(|&percent| (percent, SharedString::from(format!("{percent}%"))))
            .collect(),
        stored,
        |percent| SharedString::from(format!("{percent}%")),
    );
    let get = ctx.store();
    let set = ctx.store();
    Control::dropdown(
        options,
        move |cx: &App| SharedString::from(current(&get, cx).opacity.to_string()),
        move |value: SharedString, cx: &mut App| {
            let Ok(percent) = value.parse::<u8>() else {
                return;
            };
            if !(BACKDROP_OPACITY_MIN..=100).contains(&percent) {
                return;
            }
            set.update(cx, |store, cx| {
                store.set_pref(BACKDROP_OPACITY_KEY, Value::from(percent), cx);
            });
        },
    )
}

fn blur_field(ctx: &SectionContext) -> Control {
    let get = ctx.store();
    let set = ctx.store();
    Control::switch(
        move |cx: &App| current(&get, cx).blur,
        move |value, cx: &mut App| {
            set.update(cx, |store, cx| {
                store.set_pref_bool(BACKDROP_BLUR_KEY, value, cx)
            });
        },
    )
}

fn image_blur_field(ctx: &SectionContext, stored: u8) -> Control {
    let options = with_stored_option(
        IMAGE_BLUR_PRESETS
            .iter()
            .map(|&(px, key)| (px, ctx.t(key)))
            .collect(),
        stored,
        |px| SharedString::from(format!("{px} px")),
    );
    let get = ctx.store();
    let set = ctx.store();
    Control::dropdown(
        options,
        move |cx: &App| SharedString::from(current(&get, cx).image_blur.to_string()),
        move |value: SharedString, cx: &mut App| {
            let Ok(px) = value.parse::<u8>() else {
                return;
            };
            if px > BACKDROP_IMAGE_BLUR_MAX {
                return;
            }
            set.update(cx, |store, cx| {
                store.set_pref(BACKDROP_IMAGE_BLUR_KEY, Value::from(px), cx);
            });
        },
    )
}

/// 当前文件名 + 「选择图片…」 + 「清除」；完整路径放悬浮提示。
fn image_field(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let none_label = ctx.t("backdropImageNone");
    let choose_label = ctx.t("backdropImageChoose");
    let clear_label = ctx.t("backdropImageClear");
    let unavailable_label = ctx.t("backdropImageUnavailable");
    Control::custom(
        move |disabled: bool, key: &SharedString, window: &mut Window, cx: &mut App| {
            let prefs = current(&store, cx);
            // 图片偏好已设且窗口透明，宿主却没有可用的解码结果：加载中或无法读取。
            let unavailable = prefs.wanted_image().is_some() && backdrop_image(cx).is_none();
            let has_image = prefs.image.is_some();
            let window_handle = window.window_handle();
            let theme = active_theme(cx);
            let gap = theme.tokens().spacing.sm;
            let max_width = theme.text_extent(FILE_NAME_MAX_WIDTH);

            let (name, full_path) = match prefs.image.as_deref() {
                Some(path) => (
                    SharedString::from(display_name(path).to_owned()),
                    Some(SharedString::from(path.to_owned())),
                ),
                None => (none_label.clone(), None),
            };
            let name_view = v_flex()
                .min_w_0()
                .max_w(max_width)
                .child(
                    div()
                        .id(SharedString::from(format!("{key}-file")))
                        .min_w_0()
                        .when_some(full_path, |this, full| {
                            this.tooltip(move |window, cx| tooltip_view(full.clone(), window, cx))
                        })
                        .child(
                            meta_text(cx)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis_middle()
                                .child(name),
                        ),
                )
                .when(unavailable, |this| {
                    this.child(meta_text(cx).child(unavailable_label.clone()))
                });

            h_flex()
                .items_center()
                .gap(gap)
                .child(name_view)
                .child(
                    row_button(
                        SharedString::from(format!("{key}-choose")),
                        choose_label.clone(),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .disabled(disabled)
                    .on_click({
                        let store = store.clone();
                        let translator = translator.clone();
                        move |_, _, cx| {
                            choose_image(store.clone(), translator.clone(), window_handle, cx)
                        }
                    }),
                )
                .child(
                    row_button(
                        SharedString::from(format!("{key}-clear")),
                        clear_label.clone(),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .disabled(disabled || !has_image)
                    .on_click({
                        let store = store.clone();
                        move |_, _, cx| {
                            store.update(cx, |store, cx| {
                                store.set_pref(BACKDROP_IMAGE_KEY, Value::Null, cx);
                            });
                        }
                    }),
                )
        },
    )
}

/// 路径里的文件名；同时识别 `/` 与 `\`（Windows / UNC 路径可能出现在任何平台的偏好里）。
fn display_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

/// 弹出系统文件选择框；选中后写入图片路径，窗口不透明度仍为 100% 时一并设为默认值（否则图片被底色完全遮住）。
fn choose_image(
    store: Entity<SettingsStore>,
    translator: Translator,
    window_handle: AnyWindowHandle,
    cx: &mut App,
) {
    let receiver = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(SharedString::from(
            translator.text("backdropImageChoose").to_owned(),
        )),
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = receiver.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        let Some(path) = path.to_str() else {
            let text = translator.text("backdropImageInvalidPath").to_owned();
            let Ok(()) = window_handle.update(cx, move |_, window: &mut Window, cx| {
                window.push_notification(toast::error(text), cx);
            }) else {
                // 设置窗口已关闭，不再有可展示的位置。
                return;
            };
            return;
        };
        let path = path.to_owned();
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                let opaque =
                    !BackdropPreferences::from_values(store.preferences()).is_translucent();
                store.set_pref(BACKDROP_IMAGE_KEY, Value::String(path), cx);
                if opaque {
                    store.set_pref(
                        BACKDROP_OPACITY_KEY,
                        Value::from(BACKDROP_DEFAULT_IMAGE_OPACITY),
                        cx,
                    );
                }
            });
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use gpui::SharedString;

    use super::{display_name, with_stored_option};

    #[test]
    fn display_name_handles_every_path_flavor() {
        assert_eq!(display_name("/home/a/壁纸 2024/b c.png"), "b c.png");
        assert_eq!(display_name(r"C:\壁纸 2024\a b.png"), "a b.png");
        assert_eq!(
            display_name(r"\\nas\图片\长长长长的文件名.jpg"),
            "长长长长的文件名.jpg"
        );
        assert_eq!(display_name("/home/a/"), "a");
        assert_eq!(display_name("a.png"), "a.png");
        assert_eq!(display_name("/"), "/");
    }

    #[test]
    fn stored_value_outside_presets_becomes_a_sorted_extra_option() {
        let presets = vec![
            (0, "off".into()),
            (4, "light".into()),
            (24, "strong".into()),
        ];
        let label = |value: u8| SharedString::from(format!("{value} px"));
        let with_extra = with_stored_option(presets.clone(), 10, label);
        let values: Vec<_> = with_extra.iter().map(|(value, _)| value.as_ref()).collect();
        assert_eq!(values, ["0", "4", "10", "24"]);
        assert_eq!(with_extra[2].1.as_ref(), "10 px");
        assert_eq!(with_stored_option(presets, 4, label).len(), 3);
    }
}
