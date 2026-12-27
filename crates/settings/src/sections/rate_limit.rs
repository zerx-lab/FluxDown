//! 速率限制控件：数字 + 单位下拉（KB/s / MB/s / GB/s），落库为字节/秒；0 = 不限。
//!
//! 单位按 1024 进制，与状态栏限速预设（`mb_to_bytes`）一致。用户选的单位存于
//! 会话级 transient；外部（状态栏、其他客户端）改值后若所选单位无法精确表示新值，
//! 自动回退到能精确表示的最大单位，避免把非零限速显示成 `0`。

use std::rc::Rc;

use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, Context, Div, Entity, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::{
    h_flex,
    slider::{Slider, SliderEvent, SliderState},
};

use super::SectionContext;
use crate::store::SettingsStore;
use crate::ui::{
    Control, Getter, NumberText, Setter, UNIT_DROPDOWN_WIDTH, beside_unit, dropdown_button,
    meta_text, render_number_text,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RateUnit {
    Kb,
    Mb,
    Gb,
}

impl RateUnit {
    /// 从小到大。
    const ALL: [Self; 3] = [Self::Kb, Self::Mb, Self::Gb];

    const fn factor(self) -> i64 {
        match self {
            Self::Kb => 1 << 10,
            Self::Mb => 1 << 20,
            Self::Gb => 1 << 30,
        }
    }

    const fn id(self) -> &'static str {
        match self {
            Self::Kb => "kb",
            Self::Mb => "mb",
            Self::Gb => "gb",
        }
    }

    fn label(self) -> &'static str {
        let [_, kb, mb, gb, ..] = *fluxdown_ui_components::size_units::rate_labels();
        match self {
            Self::Kb => kb,
            Self::Mb => mb,
            Self::Gb => gb,
        }
    }

    const fn step(self) -> f64 {
        match self {
            Self::Kb => 64.0,
            Self::Mb | Self::Gb => 1.0,
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|unit| unit.id() == id)
    }
}

/// 显示精度：两位小数。
fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// 字节/秒 → 该单位下的显示值（保留两位小数）。
fn to_display(bytes: i64, unit: RateUnit) -> f64 {
    round2(bytes as f64 / unit.factor() as f64)
}

/// 显示值 → 字节/秒：先截到显示精度，保证结果在该单位下总能被 [`exact`] 还原；
/// 负数归零，溢出饱和。
fn to_bytes(value: f64, unit: RateUnit) -> i64 {
    (round2(value) * unit.factor() as f64).round().max(0.0) as i64
}

/// 该单位的两位小数显示能否无损还原为 `bytes`。
fn exact(bytes: i64, unit: RateUnit) -> bool {
    to_bytes(to_display(bytes, unit), unit) == bytes
}

/// 能精确表示 `bytes` 的最大单位；0（不限）默认 MB/s。
fn best_unit(bytes: i64) -> RateUnit {
    if bytes <= 0 {
        return RateUnit::Mb;
    }
    RateUnit::ALL
        .into_iter()
        .rev()
        .find(|unit| bytes >= unit.factor() && exact(bytes, *unit))
        .unwrap_or(RateUnit::Kb)
}

/// 用户选的单位能精确表示当前值时沿用，否则回退 [`best_unit`]。
fn effective_unit(bytes: i64, chosen: Option<RateUnit>) -> RateUnit {
    match chosen {
        Some(unit) if bytes <= 0 || exact(bytes, unit) => unit,
        _ => best_unit(bytes),
    }
}

/// 切换单位的新字节值：保留当前显示的数字，换算到新单位。
fn switch_target(bytes: i64, from: RateUnit, to: RateUnit) -> i64 {
    to_bytes(to_display(bytes, from), to)
}

/// 限速值的存放处。
#[derive(Clone, Copy)]
enum RateSource {
    Daemon(&'static str),
    /// 设备本地偏好（字节/秒整数）与缺省值。
    Pref(&'static str, i64),
}

impl RateSource {
    fn key(self) -> &'static str {
        match self {
            Self::Daemon(key) | Self::Pref(key, _) => key,
        }
    }

    fn read(self, store: &SettingsStore) -> i64 {
        match self {
            Self::Daemon(key) => store.daemon_i64(key),
            Self::Pref(key, default) => store
                .pref(key)
                .and_then(|value| {
                    value
                        .as_i64()
                        .or_else(|| value.as_u64().and_then(|value| i64::try_from(value).ok()))
                })
                .unwrap_or(default)
                .max(0),
        }
    }

    fn write(self, store: &mut SettingsStore, bytes: i64, cx: &mut Context<SettingsStore>) {
        match self {
            Self::Daemon(key) => store.set_daemon_i64(key, bytes, cx),
            Self::Pref(key, _) => store.set_pref(key, serde_json::json!(bytes), cx),
        }
    }
}

/// `key`：字节/秒 daemon 键；`unit_key`：会话内记住所选单位的 transient 键。
pub(crate) fn control(ctx: &SectionContext, key: &'static str, unit_key: &'static str) -> Control {
    rate_control(ctx, RateSource::Daemon(key), unit_key)
}

/// 设备本地偏好版速率限制控件：`key` 为偏好键（字节/秒整数），`default_bytes` 为缺省值。
pub(crate) fn pref_control(
    ctx: &SectionContext,
    key: &'static str,
    unit_key: &'static str,
    default_bytes: i64,
) -> Control {
    rate_control(ctx, RateSource::Pref(key, default_bytes), unit_key)
}

fn rate_control(ctx: &SectionContext, source: RateSource, unit_key: &'static str) -> Control {
    let store = ctx.store();
    let unlimited = ctx.t("setValueUnlimited");
    let options: Vec<_> = RateUnit::ALL
        .into_iter()
        .map(|unit| {
            (
                SharedString::from(unit.id()),
                SharedString::from(unit.label()),
            )
        })
        .collect();
    Control::field(
        move |disabled, row_key, width, window: &mut Window, cx: &mut App| {
            let bytes = source.read(store.read(cx));
            let chosen = store
                .read(cx)
                .transient(unit_key)
                .and_then(serde_json::Value::as_str)
                .and_then(RateUnit::from_id);
            let unit = effective_unit(bytes, chosen);

            let get_store = store.clone();
            let set_store = store.clone();
            let get: Getter<f64> =
                Rc::new(move |cx: &App| to_display(source.read(get_store.read(cx)), unit));
            let set: Setter<f64> = Rc::new(move |value: f64, cx: &mut App| {
                set_store.update(cx, |store, cx| {
                    source.write(store, to_bytes(value, unit), cx);
                    // 超出两位小数的输入落库时被截断；字节值可能没变（写入不通知），
                    // 强制重绘让输入框回显实际生效的值。
                    if (round2(value) - value).abs() >= f64::EPSILON {
                        cx.notify();
                    }
                });
            });
            // 数字槽按单位分键：步长与换算随单位切换重建。
            let number = render_number_text(
                0.0,
                (i64::MAX / unit.factor()) as f64,
                unit.step(),
                &get,
                &set,
                disabled,
                &SharedString::from(format!("{row_key}-{}-{}", source.key(), unit.id())),
                beside_unit(width, cx),
                NumberText {
                    unit: None,
                    zero: Some(unlimited.clone()),
                },
                window,
                cx,
            );

            let unit_store = store.clone();
            let dropdown = dropdown_button(
                format!("{row_key}-unit"),
                &options,
                SharedString::from(unit.id()),
                disabled,
                None,
                Rc::new(move |value: SharedString, cx: &mut App| {
                    let Some(next) = RateUnit::from_id(&value) else {
                        return;
                    };
                    if next == unit {
                        return;
                    }
                    unit_store.update(cx, |store, cx| {
                        // 保留输入框里的数字，只换单位：「10」+ 选 MB/s = 10 MB/s。
                        let target = switch_target(source.read(store), unit, next);
                        source.write(store, target, cx);
                        // 写入被拒（断连等）时不切单位，避免显示与实际限速不符。
                        if source.read(store) == target {
                            store.set_transient(unit_key, serde_json::json!(next.id()), cx);
                        }
                    });
                }),
                cx,
            );

            let theme = active_theme(cx);
            h_flex()
                .gap(theme.tokens().spacing.xs)
                .items_center()
                .child(number)
                .child(
                    div()
                        .flex_none()
                        .w(theme.text_extent(UNIT_DROPDOWN_WIDTH))
                        .child(dropdown),
                )
                .into_any_element()
        },
    )
}

/// 滑杆左端的速率；每 [`SLIDER_SPAN`] / [`SLIDER_OCTAVES`] 翻一倍。
const SLIDER_MIN_KB: f32 = 64.;
const SLIDER_OCTAVES: f32 = 11.;
/// 有限速率占用的滑杆长度（百分比）；再往右为不限。
const SLIDER_SPAN: f32 = 96.;
const SLIDER_UNLIMITED: f32 = 100.;
/// 滑杆下方的刻度（KB/s）。
const SLIDER_TICKS: [i64; 4] = [64, 1024, 10 * 1024, 50 * 1024];

/// 速率在滑杆上的位置（0..=100），对数刻度；超出滑杆上限的速率停在有限段末端。
fn slider_position(bytes: i64) -> f32 {
    if bytes <= 0 {
        return SLIDER_UNLIMITED;
    }
    let kb = bytes as f32 / RateUnit::Kb.factor() as f32;
    ((kb / SLIDER_MIN_KB).log2() / SLIDER_OCTAVES * SLIDER_SPAN).clamp(0., SLIDER_SPAN)
}

/// 滑杆位置对应的速率，取整到好读的数字；越过有限段即不限（0）。
fn slider_bytes(position: f32) -> i64 {
    if position > SLIDER_SPAN + 1. {
        return 0;
    }
    let kb = SLIDER_MIN_KB * (position / SLIDER_SPAN * SLIDER_OCTAVES).exp2();
    let step = if kb < 1024. {
        64.
    } else if kb < 10. * 1024. {
        512.
    } else {
        5. * 1024.
    };
    ((kb / step).round() * step) as i64 * RateUnit::Kb.factor()
}

struct SliderSlot {
    state: Entity<SliderState>,
    /// 滑杆当前代表的字节值；拖动写入后与存储相等，不再把滑块吸附到取整后的位置。
    bytes: i64,
    _subscription: Subscription,
}

/// 限速行下方的滑杆：对数刻度，最右端为不限；与数字框共用同一份值和单位。
pub(crate) fn slider(
    ctx: &SectionContext,
    key: &'static str,
    unit_key: &'static str,
    label: SharedString,
) -> impl Fn(bool, &SharedString, &mut Window, &mut App) -> Div + 'static {
    let source = RateSource::Daemon(key);
    let store = ctx.store();
    let unlimited = ctx.t("setValueUnlimited");
    move |disabled, row_key, window, cx| {
        let bytes = source.read(store.read(cx));
        let slot = window.use_keyed_state(SharedString::from(format!("{row_key}-slider")), cx, {
            let store = store.clone();
            move |_, cx| {
                let state = cx.new(|_| {
                    SliderState::new()
                        .step(0.5)
                        .default_value(slider_position(bytes))
                });
                let subscription = cx.subscribe(
                    &state,
                    move |slot: &mut SliderSlot, _, event: &SliderEvent, cx| {
                        let SliderEvent::Change(value) = event else {
                            return;
                        };
                        let target = slider_bytes(value.end());
                        if target == slot.bytes {
                            return;
                        }
                        slot.bytes = target;
                        store.update(cx, |store, cx| {
                            source.write(store, target, cx);
                            if target > 0 {
                                let unit = if target >= RateUnit::Mb.factor() {
                                    RateUnit::Mb
                                } else {
                                    RateUnit::Kb
                                };
                                store.set_transient(unit_key, serde_json::json!(unit.id()), cx);
                            }
                        });
                    },
                );
                SliderSlot {
                    state,
                    bytes,
                    _subscription: subscription,
                }
            }
        });
        if slot.read(cx).bytes != bytes {
            slot.update(cx, |slot, cx| {
                slot.bytes = bytes;
                slot.state.update(cx, |state, cx| {
                    state.set_value(slider_position(bytes), window, cx);
                });
            });
        }

        let theme = active_theme(cx);
        let spacing = theme.tokens().spacing;
        let tick = |bytes: i64| {
            let unit = best_unit(bytes);
            SharedString::from(format!("{} {}", to_display(bytes, unit), unit.label()))
        };
        // 刻度文字以各自位置为中心；两端贴边，不超出滑杆。
        let ticks = SLIDER_TICKS.into_iter().enumerate().map(|(index, kb)| {
            let bytes = kb * RateUnit::Kb.factor();
            div()
                .absolute()
                .top_0()
                .left(relative(slider_position(bytes) / 100.))
                .w(px(0.))
                .flex()
                .when(index > 0, |this| this.justify_center())
                .child(
                    meta_text(cx)
                        .flex_none()
                        .whitespace_nowrap()
                        .child(tick(bytes)),
                )
        });
        div()
            .w_full()
            .pt(spacing.xs)
            .child(
                Slider::new(&slot.read(cx).state)
                    .disabled(disabled)
                    .accessibility_label(label.clone()),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(theme.tokens().typography.xs.line_height)
                    .children(ticks)
                    .child(
                        meta_text(cx)
                            .absolute()
                            .top_0()
                            .right_0()
                            .child(unlimited.clone()),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: i64 = 1 << 20;

    #[test]
    fn slider_ends_are_lowest_rate_and_unlimited() {
        assert_eq!(slider_bytes(0.), 64 * 1024);
        assert_eq!(slider_bytes(SLIDER_UNLIMITED), 0);
        assert!(slider_position(0) > slider_position(i64::MAX));
    }

    #[test]
    fn slider_position_and_rate_agree_on_ticks() {
        for kb in SLIDER_TICKS {
            let bytes = kb * 1024;
            assert_eq!(slider_bytes(slider_position(bytes)), bytes);
        }
    }

    #[test]
    fn unlimited_keeps_chosen_unit_and_defaults_to_mb() {
        assert_eq!(effective_unit(0, None), RateUnit::Mb);
        assert_eq!(effective_unit(0, Some(RateUnit::Gb)), RateUnit::Gb);
        assert!(to_display(0, RateUnit::Gb).abs() < f64::EPSILON);
    }

    #[test]
    fn best_unit_picks_largest_exact_unit() {
        assert_eq!(best_unit(5 << 30), RateUnit::Gb);
        assert_eq!(best_unit(3 * MB / 2), RateUnit::Mb);
        assert_eq!(best_unit(512 * 1024), RateUnit::Kb);
        assert_eq!(best_unit(1000), RateUnit::Kb);
    }

    #[test]
    fn chosen_unit_that_would_hide_a_limit_falls_back() {
        // 512 KB/s 用 GB/s 两位小数会显示成 0（= 不限），必须回退。
        assert_eq!(effective_unit(512 * 1024, Some(RateUnit::Gb)), RateUnit::Kb);
        assert_eq!(effective_unit(3 * MB / 2, Some(RateUnit::Kb)), RateUnit::Kb);
    }

    #[test]
    fn typed_decimals_round_trip_through_bytes() {
        let bytes = to_bytes(0.3, RateUnit::Mb);
        assert!((to_display(bytes, RateUnit::Mb) - 0.3).abs() < f64::EPSILON);
        assert_eq!(to_bytes(1.5, RateUnit::Gb), 3 << 29);
    }

    #[test]
    fn typing_never_makes_the_unit_jump() {
        // 超精度输入与步进产生的浮点噪声都必须落在所选单位可精确表示的值上，
        // 否则下一帧单位会自己跳走、输入框被重建。
        let typed = [
            0.01,
            0.1,
            0.123,
            0.30000000000000004,
            1.005,
            2.3,
            999.99,
            123_456.789,
        ];
        for unit in RateUnit::ALL {
            for value in typed {
                let bytes = to_bytes(value, unit);
                assert_eq!(effective_unit(bytes, Some(unit)), unit, "{value} {unit:?}");
                assert!((to_display(bytes, unit) - round2(value)).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn switching_unit_keeps_the_shown_number() {
        assert_eq!(
            switch_target(10 * 1024, RateUnit::Kb, RateUnit::Mb),
            10 * MB
        );
        assert_eq!(
            switch_target(3 * MB / 2, RateUnit::Mb, RateUnit::Gb),
            3 << 29
        );
        assert_eq!(switch_target(0, RateUnit::Mb, RateUnit::Kb), 0);
        let bytes = switch_target(to_bytes(0.3, RateUnit::Mb), RateUnit::Mb, RateUnit::Kb);
        assert!((to_display(bytes, RateUnit::Kb) - 0.3).abs() < f64::EPSILON);
        assert_eq!(effective_unit(bytes, Some(RateUnit::Kb)), RateUnit::Kb);
    }

    #[test]
    fn negative_input_clamps_to_unlimited() {
        assert_eq!(to_bytes(-4.0, RateUnit::Kb), 0);
    }
}
