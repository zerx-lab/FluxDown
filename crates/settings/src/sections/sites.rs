//! 网站：默认 User-Agent、限制连接数的网站；子页为按网站设置 User-Agent、登录信息、附加请求头。

use fluxdown_ui_components::{ButtonVariant, FluxIcon, loading_button};
use gpui::{App, SharedString};

use super::{SectionContext, site_auth, site_request_headers, site_user_agent_rules, user_agent};
use crate::ui::{Control, NavGroup, SettingsPage, SettingsRow, SettingsSection};

const PAGE: &str = "sites";
const UA_TAB: &str = "ua";
const AUTH_TAB: &str = "auth";
const HEADERS_TAB: &str = "headers";

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    load_conn_policy(ctx, cx);
    site_auth::load(ctx, cx);
    // 旧版后台服务没有这两项设置时，入口与子页一起隐藏。
    let ua_rules = site_user_agent_rules::rule_count(ctx, cx);
    let header_rules = site_request_headers::rule_count(ctx, cx);
    let rules_value = |count: usize| {
        if count == 0 {
            ctx.t("setValueUnset")
        } else {
            ctx.t_count("setValueRules", count)
        }
    };

    let mut identity = ctx.section("Identity").row(user_agent::row(ctx));
    if let Some(count) = ua_rules {
        identity = identity.row(ctx.subpage(PAGE, UA_TAB, "SiteUa", rules_value(count)));
    }
    let mut access =
        ctx.section("Access")
            .row(ctx.subpage(PAGE, AUTH_TAB, "SiteAuth", auth_value(ctx, cx)));
    if let Some(count) = header_rules {
        access = access.row(ctx.subpage(PAGE, HEADERS_TAB, "SiteHeaders", rules_value(count)));
    }
    access = access.row(conn_policy_row(ctx, cx));

    let mut page = ctx
        .page(PAGE, NavGroup::Network, "Sites", FluxIcon::Globe)
        .sections([identity, access]);
    if ua_rules.is_some() {
        page = page.tab(
            ctx.subtab(UA_TAB, "SiteUa")
                .action(site_user_agent_rules::add_action(ctx))
                .section(
                    SettingsSection::new()
                        .subtitle(ctx.t("setSubSiteUaNote"))
                        .row(site_user_agent_rules::row(ctx)),
                ),
        );
    }
    page = page.tab(
        ctx.subtab(AUTH_TAB, "SiteAuth")
            .action(site_auth::clear_action(ctx))
            .section(
                SettingsSection::new()
                    .subtitle(ctx.t("setSubSiteAuthNote"))
                    .row(site_auth::row(ctx)),
            ),
    );
    if header_rules.is_some() {
        page = page.tab(
            ctx.subtab(HEADERS_TAB, "SiteHeaders")
                .action(site_request_headers::add_action(ctx))
                .section(
                    SettingsSection::new()
                        .subtitle(ctx.t("setSubSiteHeadersNote"))
                        .row(site_request_headers::row(ctx)),
                ),
        );
    }
    page
}

/// 登录信息入口的当前值；首次读取未返回前留空。
fn auth_value(ctx: &SectionContext, cx: &App) -> SharedString {
    let store = ctx.store.read(cx);
    match store.site_auth().len() {
        0 if store.is_busy("siteAuth") => SharedString::default(),
        0 => ctx.t("setValueUnset"),
        count => ctx.t_count("setValueSites", count),
    }
}

fn load_conn_policy(ctx: &SectionContext, cx: &mut App) {
    let store = ctx.store.read(cx);
    // 先只读判定：渲染期写 store 会让其他读它的 retained 视图白白重建。
    if store.conn_policy().is_none()
        && !store.load_attempted("connPolicy")
        && ctx
            .store
            .update(cx, |store, _| store.begin_load("connPolicy"))
    {
        ctx.store.update(cx, |store, cx| store.load_conn_policy(cx));
    }
}

/// 后台服务记住的连接数上限（被网站以 403 / 429 拒绝后学到的）。
fn conn_policy_row(ctx: &SectionContext, cx: &App) -> SettingsRow {
    let count = ctx
        .store
        .read(cx)
        .conn_policy()
        .map_or(0, |summary| summary.domain_count);
    let description = if count == 0 {
        ctx.t("connPolicyCacheEmpty")
    } else {
        ctx.t_with("setConnPolicyCount", &[("n", &count.to_string())])
    };
    let store = ctx.store();
    let clear = ctx.t("connPolicyCacheClear");
    ctx.setting(
        "ConnPolicyCache",
        Control::custom(move |disabled, _key, _window, cx: &mut App| {
            let busy = store.read(cx).is_busy("connPolicy");
            let clearing = store.read(cx).is_busy_tagged("connPolicy", "clear");
            let clear_store = store.clone();
            loading_button(
                "sites-clear-conn-policy",
                clear.clone(),
                ButtonVariant::Secondary,
                clearing,
                cx,
            )
            .disabled(disabled || busy || count == 0)
            .on_click(move |_, _, cx| {
                clear_store.update(cx, |store, cx| {
                    store.clear_conn_policy(cx);
                    store.tag_busy("connPolicy", "clear");
                });
            })
        }),
    )
    .description(description)
}
