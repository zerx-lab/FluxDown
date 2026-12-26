//! 插件设置页：首页（入口、待办、已安装、专属、高级）与插件市场、默认插件、组件子页。

use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{ComponentTokens, ExtendedTokens, SemanticThemeTokens};

pub(crate) mod home;
pub mod managed_components;
pub mod market_favorites;
pub(crate) mod market_page;
pub mod plugins;
pub mod private_plugins;
pub mod resolver_conflicts;
pub mod site_defaults;
pub(crate) mod sync_consent;

/// 一帧内不变的渲染输入：文案、主题 token 与本地服务连接状态。
#[derive(Clone, Copy)]
pub(crate) struct Frame<'a> {
    pub translator: &'a Translator,
    pub tokens: &'a SemanticThemeTokens,
    pub extended: &'a ExtendedTokens,
    pub components: &'a ComponentTokens,
    pub stale: bool,
}
