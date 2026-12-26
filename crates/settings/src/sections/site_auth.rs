//! 已保存的网站 HTTP Basic 登录信息（只列网站与用户名，可逐条删除或全部清除）。

use fluxdown_ui_components::{ButtonVariant, FluxIcon, loading_button};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, IntoElement as _, ParentElement, SharedString, Styled,
    prelude::FluentBuilder as _,
};
use gpui_component::{h_flex, v_flex};

use super::SectionContext;
use crate::ui::{SettingsRow, body_text, empty_state, meta_text, row_loading_danger_button};

/// 首次构建网站页时读取一次。
pub(super) fn load(ctx: &SectionContext, cx: &mut App) {
    // 先只读判定：渲染期写 store 会让其他读它的 retained 视图白白重建。
    if !ctx.store.read(cx).load_attempted("siteAuth")
        && ctx
            .store
            .update(cx, |store, _| store.begin_load("siteAuth"))
    {
        ctx.store.update(cx, |store, cx| store.load_site_auth(cx));
    }
}

/// 页标题右侧的「全部清除」。
pub(super) fn clear_action(ctx: &SectionContext) -> impl Fn(&mut App) -> AnyElement + 'static {
    let store = ctx.store();
    let clear_all = ctx.t("settingsSiteAuthClearAll");
    move |cx: &mut App| {
        let state = store.read(cx);
        let busy = state.is_busy("siteAuth");
        let clearing = state.is_busy_tagged("siteAuth", "clearAll");
        let empty = state.site_auth().is_empty();
        let clear_store = store.clone();
        loading_button(
            "site-auth-clear",
            clear_all.clone(),
            ButtonVariant::Secondary,
            clearing,
            cx,
        )
        .disabled(busy || empty)
        .on_click(move |_, _, cx| {
            clear_store.update(cx, |store, cx| {
                store.clear_site_auth(cx);
                store.tag_busy("siteAuth", "clearAll");
            });
        })
        .into_any_element()
    }
}

pub(super) fn row(ctx: &SectionContext) -> SettingsRow {
    let store = ctx.store();
    let empty_title = ctx.t("settingsSiteAuthEmpty");
    let empty_desc = ctx.t("setSubSiteAuthDesc");
    let user_label = ctx.t("setProxyUsername");
    let delete = ctx.t("delete");
    ctx.describe(
        "SettingsSiteAuthTitle",
        SettingsRow::custom(move |disabled, _key, _window, cx: &mut App| {
            let theme = active_theme(cx);
            let tokens = theme.tokens().clone();
            let hairline = theme.extended().colors.hairline;
            let entries = store.read(cx).site_auth().to_vec();
            let busy = store.read(cx).is_busy("siteAuth");
            if entries.is_empty() {
                return empty_state(FluxIcon::User, empty_title.clone(), empty_desc.clone(), cx)
                    .into_any_element();
            }
            let last = entries.len() - 1;
            let mut column = v_flex().w_full();
            for (index, entry) in entries.into_iter().enumerate() {
                let site = SharedString::from(entry.site);
                let user = SharedString::from(format!("{user_label} {}", entry.user));
                let delete_store = store.clone();
                let delete_site = site.clone();
                let deleting = store.read(cx).is_busy_tagged("siteAuth", &site);
                column = column.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(tokens.spacing.md)
                        .py(tokens.spacing.xs)
                        .when(index < last, |row| row.border_b_1().border_color(hairline))
                        .child(
                            v_flex()
                                .min_w_0()
                                .gap(tokens.spacing.xxs)
                                .child(body_text(cx).truncate().child(site.clone()))
                                .child(meta_text(cx).truncate().child(user)),
                        )
                        .child(
                            row_loading_danger_button(
                                SharedString::from(format!("site-auth-delete-{site}")),
                                delete.clone(),
                                deleting,
                                cx,
                            )
                            .disabled(disabled || busy)
                            .on_click(move |_, _, cx| {
                                let site = delete_site.clone();
                                delete_store.update(cx, |store, cx| {
                                    store.delete_site_auth(&site, cx);
                                    store.tag_busy("siteAuth", site);
                                });
                            }),
                        ),
                );
            }
            column.into_any_element()
        }),
    )
}
