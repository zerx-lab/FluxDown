//! 插件页的「同步来的插件等待授权」：从 `agent.sync.pending`（kind = consent）取出成员键，
//! 把对应的已安装插件置顶并给出条数提示。授权本身仍由本机用户在授权对话框里确认。
//!
//! 同步状态（含待处理计数）变过之后在下次渲染时重新拉取一次，不轮询。

use std::collections::HashSet;

use fluxdown_protocol::sync_collections::{PLUGINS_SCOPE, collection_scope_of, member_key};
use fluxdown_protocol::{PluginDto, RpcErrorData, SyncPendingDto, SyncPendingKind, SyncStatusDto};
use serde_json::Value;

#[derive(Default)]
pub(crate) struct SyncConsentUi {
    /// 等待授权的插件成员键（`plugins.installed` 范围）。
    keys: HashSet<String>,
    /// 拉取时的同步状态；与当前状态不同即失效。
    loaded_for: Option<SyncStatusDto>,
    loading: bool,
}

impl SyncConsentUi {
    /// 是否需要（重新）拉取：只在同步开启、本地服务在线且状态变过之后。
    #[must_use]
    pub(crate) fn needs_load(&self, status: &SyncStatusDto, offline: bool) -> bool {
        status.enabled && !offline && !self.loading && self.loaded_for.as_ref() != Some(status)
    }

    pub(crate) fn begin_load(&mut self) {
        self.loading = true;
    }

    pub(crate) fn absorb(&mut self, stamp: SyncStatusDto, result: Result<Value, RpcErrorData>) {
        self.loading = false;
        // 失败或形状不符保留上一份；同一状态下不重试，状态变化后自然重新拉取。
        self.loaded_for = Some(stamp);
        let pending = result
            .ok()
            .and_then(|value| serde_json::from_value::<Vec<SyncPendingDto>>(value).ok());
        if let Some(pending) = pending {
            self.keys = pending
                .into_iter()
                .filter(|item| {
                    item.kind == SyncPendingKind::Consent
                        && collection_scope_of(&item.key) == Some(PLUGINS_SCOPE)
                })
                .map(|item| item.key)
                .collect();
        }
    }

    /// 同步关闭后旧快照不再显示。
    #[must_use]
    pub(crate) fn waiting(&self, status: &SyncStatusDto) -> &HashSet<String> {
        static EMPTY: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();
        if status.enabled {
            &self.keys
        } else {
            EMPTY.get_or_init(HashSet::new)
        }
    }
}

/// 列表顺序：等待授权的同步插件在前，其余保持原有相对顺序。
#[must_use]
pub(crate) fn display_order(plugins: &[PluginDto], waiting: &HashSet<String>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..plugins.len()).collect();
    if !waiting.is_empty() {
        order.sort_by_key(|&index| {
            !waiting.contains(&member_key(PLUGINS_SCOPE, &plugins[index].identity))
        });
    }
    order
}

/// 置顶的插件数（提示条里的条数）：等待项里确实已安装的插件。
#[must_use]
pub(crate) fn waiting_count(plugins: &[PluginDto], waiting: &HashSet<String>) -> usize {
    if waiting.is_empty() {
        return 0;
    }
    plugins
        .iter()
        .filter(|plugin| waiting.contains(&member_key(PLUGINS_SCOPE, &plugin.identity)))
        .count()
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::ApplicationErrorCode;
    use serde_json::json;

    use super::*;

    fn enabled(revision: u64) -> SyncStatusDto {
        SyncStatusDto {
            enabled: true,
            revision,
            ..Default::default()
        }
    }

    fn plugin(identity: &str) -> Result<PluginDto, serde_json::Error> {
        serde_json::from_value(json!({
            "identity": identity,
            "name": identity,
            "version": "1.0.0",
            "enabled": true,
            "devMode": false,
            "disabledReason": "",
            "settings": [],
            "settingsValues": {},
        }))
    }

    fn pending(key: &str, kind: &str) -> Value {
        json!({ "id": format!("{kind}:{key}"), "kind": kind, "key": key, "label": "p" })
    }

    #[test]
    fn loads_once_per_status_and_only_while_sync_is_on() {
        let mut ui = SyncConsentUi::default();
        assert!(!ui.needs_load(&SyncStatusDto::default(), false));
        let status = enabled(1);
        assert!(ui.needs_load(&status, false));
        assert!(!ui.needs_load(&status, true), "offline keeps the old data");
        ui.begin_load();
        assert!(!ui.needs_load(&status, false), "already loading");
        ui.absorb(
            status.clone(),
            Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true)),
        );
        assert!(!ui.needs_load(&status, false), "no retry in the same state");
        assert!(ui.needs_load(&enabled(2), false), "a new status reloads");
    }

    #[test]
    fn consent_items_of_the_plugins_scope_pin_their_plugins() -> Result<(), serde_json::Error> {
        let plugins = [plugin("a@x")?, plugin("b@x")?, plugin("c@x")?];
        let b = member_key(PLUGINS_SCOPE, "b@x");
        let status = enabled(1);
        let mut ui = SyncConsentUi::default();
        ui.begin_load();
        ui.absorb(
            status.clone(),
            Ok(json!([
                pending(&b, "consent"),
                pending(&member_key(PLUGINS_SCOPE, "a@x"), "needsPlugin"),
                pending(&member_key("rss.sources", "feed"), "consent"),
            ])),
        );
        let waiting = ui.waiting(&status);
        assert_eq!(waiting.len(), 1);
        assert_eq!(display_order(&plugins, waiting), vec![1, 0, 2]);
        assert_eq!(waiting_count(&plugins, waiting), 1);
        // 同步关闭后不再置顶。
        let off = SyncStatusDto::default();
        assert_eq!(display_order(&plugins, ui.waiting(&off)), vec![0, 1, 2]);
        assert_eq!(waiting_count(&plugins, ui.waiting(&off)), 0);
        Ok(())
    }
}
