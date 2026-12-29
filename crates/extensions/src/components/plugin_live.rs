//! 插件列表的实时视图：打开中的详情面板按 identity 跟随最新列表，而不是持有打开时的快照。
//!
//! `ExtensionsView` 在插件列表整体替换（快照 / `PluginsChanged` / 熔断）后更新 [`LivePlugins`]，
//! 面板内的实体通过 `observe_in` 读取它；插件被卸载时面板自行关闭。

use fluxdown_protocol::PluginDto;
use gpui::Context;

/// 最近一次已知的插件列表（断连期间保持不变，避免把「未知」当成「已卸载」）。
#[derive(Default)]
pub struct LivePlugins {
    plugins: Vec<PluginDto>,
    stale: bool,
}

impl LivePlugins {
    pub fn plugin(&self, identity: &str) -> Option<&PluginDto> {
        self.plugins
            .iter()
            .find(|plugin| plugin.identity == identity)
    }

    /// 整体替换；断连时保留最后快照，只更新 stale 标记。
    pub fn replace(&mut self, plugins: &[PluginDto], stale: bool, cx: &mut Context<Self>) {
        if !stale {
            self.plugins = plugins.to_vec();
        }
        let changed = self.stale != stale || !stale;
        self.stale = stale;
        if changed {
            cx.notify();
        }
    }

    pub fn is_stale(&self) -> bool {
        self.stale
    }
}
