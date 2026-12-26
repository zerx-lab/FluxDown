//! 默认 User-Agent：预设下拉；选「自定义」时输入框在下方展开。

use std::rc::Rc;

use fluxdown_ui_components::{ButtonVariant, ControlExt as _, Reveal, level_transition};
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, Entity, ParentElement, SharedString, Styled, Subscription, Window, div,
};
use gpui_component::{
    h_flex,
    input::{Input, InputEvent, InputState},
};

use super::SectionContext;
use crate::store::SettingsStore;
use crate::ui::{Control, SettingsRow, dropdown_button, row_button};

pub(crate) const UA_KEY: &str = "global_user_agent";
/// 下拉选了「自定义」但输入框还没有值时的界面状态。
const CUSTOM_MODE: &str = "ua_custom_mode";

/// 预设 UA（key → UA 字符串），与下载表单及 Web 端保持同步。
pub(crate) const UA_PRESETS: &[(&str, &str)] = &[
    (
        "chrome",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
    ),
    (
        "firefox",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:147.0) Gecko/20100101 Firefox/147.0",
    ),
    (
        "edge",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36 Edg/145.0.3800.70",
    ),
    (
        "safari",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3.1 Safari/605.1.15",
    ),
];

/// UA 字符串 → 预设键；空 = `default`，未命中 = `custom`。
#[must_use]
pub(crate) fn detect_preset(ua: &str) -> &'static str {
    if ua.is_empty() {
        return "default";
    }
    UA_PRESETS
        .iter()
        .find(|(_, value)| *value == ua)
        .map_or("custom", |(key, _)| key)
}

fn custom_active(store: &SettingsStore, current: &str) -> bool {
    store
        .transient(CUSTOM_MODE)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || detect_preset(current) == "custom"
}

struct CustomSlot {
    input: Entity<InputState>,
    last_synced: SharedString,
    _subscription: Subscription,
}

pub(crate) fn row(ctx: &SectionContext) -> SettingsRow {
    ctx.setting("UserAgent", preset_control(ctx))
        .footer(custom_area(ctx))
}

fn preset_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let options: Vec<(SharedString, SharedString)> = vec![
        (
            SharedString::from("default"),
            ctx.t("userAgentPresetDefault"),
        ),
        (SharedString::from("chrome"), ctx.t("userAgentPresetChrome")),
        (
            SharedString::from("firefox"),
            ctx.t("userAgentPresetFirefox"),
        ),
        (SharedString::from("edge"), ctx.t("userAgentPresetEdge")),
        (SharedString::from("safari"), ctx.t("userAgentPresetSafari")),
        (SharedString::from("custom"), ctx.t("userAgentPresetCustom")),
    ];
    let manage_label = ctx.t("userAgentManagePresets");
    let translator = ctx.translator.clone();
    Control::field(move |disabled, key, width, _: &mut Window, cx: &mut App| {
        let state = store.read(cx);
        let current = state.daemon_str(UA_KEY);
        let saved = fluxdown_protocol::user_agent_presets::from_preference(
            state.pref(fluxdown_protocol::user_agent_presets::PREF_KEY),
        );
        let custom_values: Vec<String> = saved.iter().map(|preset| preset.value.clone()).collect();
        let mut items = options.clone();
        items.extend(
            saved.iter().enumerate().map(|(index, preset)| {
                (format!("saved:{index}").into(), preset.name.clone().into())
            }),
        );
        let selected = if custom_active(state, &current) {
            custom_values
                .iter()
                .position(|value| value == &current)
                .map_or_else(
                    || SharedString::from("custom"),
                    |index| format!("saved:{index}").into(),
                )
        } else {
            SharedString::from(detect_preset(&current))
        };
        let select_store = store.clone();
        let dropdown = dropdown_button(
            format!("{key}-preset-dropdown"),
            &items,
            selected,
            disabled,
            None,
            Rc::new(move |value: SharedString, cx: &mut App| {
                select_store.update(cx, |store, cx| match value.as_ref() {
                    "default" => {
                        store.set_transient(CUSTOM_MODE, serde_json::json!(false), cx);
                        store.set_daemon(UA_KEY, "", cx);
                    }
                    "custom" => {
                        store.set_transient(CUSTOM_MODE, serde_json::json!(true), cx);
                    }
                    preset_key => {
                        store.set_transient(CUSTOM_MODE, serde_json::json!(false), cx);
                        if let Some((_, ua)) = UA_PRESETS.iter().find(|(k, _)| *k == preset_key) {
                            store.set_daemon(UA_KEY, *ua, cx);
                        } else if let Some(index) = preset_key
                            .strip_prefix("saved:")
                            .and_then(|s| s.parse::<usize>().ok())
                            && let Some(value) = custom_values.get(index)
                        {
                            store.set_daemon(UA_KEY, value.clone(), cx);
                        }
                    }
                });
            }),
            cx,
        );
        let store_for_manage = store.clone();
        let translator_for_manage = translator.clone();
        let theme = active_theme(cx);
        h_flex()
            .gap(theme.tokens().spacing.xs)
            .items_center()
            .child(
                row_button(
                    SharedString::from(format!("{key}-manage-user-agent-presets")),
                    manage_label.clone(),
                    ButtonVariant::Ghost,
                    cx,
                )
                .disabled(disabled)
                .on_click(move |_, window, cx| {
                    super::user_agent_presets_dialog::open(
                        store_for_manage.clone(),
                        translator_for_manage.clone(),
                        window,
                        cx,
                    );
                }),
            )
            .child(
                div()
                    .w(width.unwrap_or_else(|| theme.text_extent(crate::ui::CONTROL_WIDTH)))
                    .child(dropdown),
            )
    })
}

/// 行下方：自定义 UA 输入框（高度展开）。
fn custom_area(
    ctx: &SectionContext,
) -> impl Fn(bool, &SharedString, &mut Window, &mut App) -> gpui::Div + 'static {
    let store = ctx.store();
    let placeholder = ctx.t("userAgentPlaceholder");
    move |disabled, key, window: &mut Window, cx: &mut App| {
        let current = SharedString::from(store.read(cx).daemon_str(UA_KEY));
        let active = custom_active(store.read(cx), &current);
        let slot = window.use_keyed_state(SharedString::from(format!("{key}-custom")), cx, {
            let store = store.clone();
            let current = current.clone();
            let placeholder = placeholder.clone();
            move |window, cx| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(current.clone())
                        .placeholder(placeholder)
                });
                let _subscription = cx.subscribe(
                    &input,
                    move |slot: &mut CustomSlot, input, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change | InputEvent::Blur) {
                            let value = input.read(cx).value();
                            if value != slot.last_synced {
                                slot.last_synced = value.clone();
                                store.update(cx, |store, cx| {
                                    store.set_daemon(UA_KEY, value.to_string(), cx)
                                });
                            }
                        }
                    },
                );
                CustomSlot {
                    input,
                    last_synced: current,
                    _subscription,
                }
            }
        });
        slot.update(cx, |slot, cx| {
            // daemon 对 Text 键 trim 归一化；按 trim 比较，避免逐字输入的尾随空格被回写抹掉。
            if slot.last_synced.trim() != current.trim() {
                slot.last_synced = current.clone();
                slot.input
                    .update(cx, |input, cx| input.set_value(current.clone(), window, cx));
            }
        });
        let progress = level_transition(
            SharedString::from(format!("{key}-custom-progress")),
            if active { 1. } else { 0. },
            window,
            cx,
        );
        let spacing = active_theme(cx).tokens().spacing;
        let input = (progress > 0.).then(|| {
            let input = slot.read(cx).input.clone();
            div()
                .w_full()
                .pt(spacing.sm)
                .opacity(progress)
                .child(Input::new(&input).control(cx).w_full().disabled(disabled))
        });
        div().w_full().child(Reveal::new(
            SharedString::from(format!("{key}-custom-reveal")),
            progress,
            div().w_full().children(input),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_presets() {
        assert_eq!(detect_preset(""), "default");
        assert_eq!(detect_preset(UA_PRESETS[0].1), "chrome");
        assert_eq!(detect_preset("Custom/1.0"), "custom");
    }
}
