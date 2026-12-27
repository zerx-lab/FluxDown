//! 插件：扩展 capability 注入的整页视图。

use fluxdown_ui_components::FluxIcon;
use gpui::{AnyView, SharedString};

use super::SectionContext;
use crate::ui::{NavGroup, SettingsPage, SettingsTab};

pub(crate) const PAGE: &str = "extensions";

pub(crate) fn page(ctx: &SectionContext, view: Option<AnyView>) -> SettingsPage {
    let tab = SettingsTab::new("", SharedString::default());
    ctx.page(PAGE, NavGroup::System, "Plugins", FluxIcon::Package)
        .tab(match view {
            Some(view) => tab.view(view),
            None => tab,
        })
}
