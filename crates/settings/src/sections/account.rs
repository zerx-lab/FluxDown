//! 账户：账户 capability 注入的整页视图；「推介有奖」是它的子页。

use fluxdown_ui_components::FluxIcon;
use gpui::{AnyView, SharedString};

use super::SectionContext;
use crate::ui::{NavGroup, SettingsPage, SettingsSection, SettingsTab};
use crate::view::ReferralPage;

const REFERRAL_TAB: &str = "referral";

pub(crate) fn page(
    ctx: &SectionContext,
    account: Option<AnyView>,
    referral: ReferralPage,
) -> SettingsPage {
    let page = ctx.page("account", NavGroup::Account, "Account", FluxIcon::User);
    let mut main = SettingsTab::new("", SharedString::default());
    if let Some(view) = account {
        main = main.view(view);
    }
    let ReferralPage::Shown(view) = referral else {
        return page.tab(main);
    };
    let entry = ctx.subpage("account", REFERRAL_TAB, "Referral", "");
    let mut sub = ctx.subtab(REFERRAL_TAB, "Referral");
    if let Some(view) = view {
        sub = sub.view(view).fill_height();
    }
    page.tab(main.section(SettingsSection::new().row(entry)))
        .tab(sub)
}
