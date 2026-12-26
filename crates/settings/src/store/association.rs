//! 默认打开方式（`.torrent` 文件、`magnet:` 与 `ed2k://` 链接）：状态来自 agent 的系统探测，叠加用户的
//! 手动关闭；切换即调用 agent 注册 / 注销。

use fluxdown_protocol::{
    ApplicationErrorCode, PlatformIntegrationDto, capture_link::OpenAssociation, method,
};
use gpui::Context;
use serde_json::json;

use super::SettingsStore;

/// 链接类关联的 URL scheme；种子文件没有。
const fn scheme(association: OpenAssociation) -> Option<&'static str> {
    match association {
        OpenAssociation::Torrent => None,
        OpenAssociation::Magnet => Some("magnet"),
        OpenAssociation::Ed2k => Some("ed2k"),
    }
}

fn probed(dto: &PlatformIntegrationDto, association: OpenAssociation) -> bool {
    match scheme(association) {
        Some(scheme) => dto.url_protocols.get(scheme).copied().unwrap_or(false),
        None => dto.torrent_associated,
    }
}

impl SettingsStore {
    /// 本机能否更改该关联的默认程序；断线只读或尚未探测到时为否。
    #[must_use]
    pub fn association_supported(&self, association: OpenAssociation) -> bool {
        !self.is_read_only()
            && self
                .integration()
                .is_some_and(|dto| match scheme(association) {
                    Some(_) => dto.url_protocol_supported,
                    None => dto.file_association_supported,
                })
    }

    /// 该关联此刻由 FluxDown 打开：系统探测为已关联，且用户未手动关闭。
    ///
    /// macOS Launch Services 没有「无默认处理程序」：FluxDown 是唯一候选时，关闭后系统仍
    /// 回落到 FluxDown，探测值恒为 true。opt-out 偏好让用户的「关闭」压过探测值，否则开关会被
    /// 立即顶回开启；agent 也据此拦截系统交来的链接 / 文件。
    #[must_use]
    pub fn association_enabled(&self, association: OpenAssociation) -> bool {
        self.integration()
            .is_some_and(|dto| probed(dto, association))
            && !self.pref_bool(association.opt_out_pref_key(), false)
    }

    /// 设为 / 取消默认打开方式；系统可能弹出确认框。
    pub fn set_association(
        &mut self,
        association: OpenAssociation,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let opt_out = association.opt_out_pref_key();
        self.set_pref_bool(opt_out, !enabled, cx);
        let (method, params) = match scheme(association) {
            Some(scheme) => (
                method::AGENT_PLATFORM_SET_URL_PROTOCOL,
                json!({ "scheme": scheme, "enabled": enabled }),
            ),
            None => (
                method::AGENT_PLATFORM_SET_FILE_ASSOCIATION,
                json!({ "enabled": enabled }),
            ),
        };
        self.call_with(
            "integration",
            method,
            params,
            cx,
            move |this, result, cx| match result {
                // 用户在 macOS 确认框里拒绝了变更：关闭时选「继续使用 FluxDown」→ 系统默认仍是
                // FluxDown，撤销刚写的 opt-out（否则开关显示关闭、捕获入口还会拦截系统交来的
                // 文件 / 链接）；开启时拒绝 → opt-out 本就为 false。不报错，重新探测。
                Err(error) if error.code == ApplicationErrorCode::Cancelled => {
                    this.set_pref_bool(opt_out, false, cx);
                    this.load_integration(cx);
                }
                result => this.absorb_integration(result, cx),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use serde_json::Value;

    use super::*;
    use crate::port::{PortFuture, SettingsPort};

    const ALL: [OpenAssociation; 3] = [
        OpenAssociation::Torrent,
        OpenAssociation::Magnet,
        OpenAssociation::Ed2k,
    ];

    struct NullPort;

    impl SettingsPort for NullPort {
        fn call(&self, _: &'static str, _: Value) -> PortFuture<Value> {
            Box::pin(async { Ok(Value::Null) })
        }
    }

    fn store(associated: bool) -> SettingsStore {
        let mut store = SettingsStore::new(Arc::new(NullPort));
        store.integration = Some(PlatformIntegrationDto {
            torrent_associated: associated,
            url_protocols: BTreeMap::from([
                ("magnet".to_owned(), associated),
                ("ed2k".to_owned(), associated),
            ]),
            ..PlatformIntegrationDto::default()
        });
        store
    }

    #[test]
    fn user_opt_out_wins_over_sticky_system_probe() {
        // macOS：唯一候选时清空默认处理程序无效，探测仍报告已关联。
        for association in ALL {
            let mut store = store(true);
            assert!(store.association_enabled(association));
            store
                .preferences
                .values
                .insert(association.opt_out_pref_key().to_owned(), true.into());
            assert!(!store.association_enabled(association));
        }
    }

    #[test]
    fn a_missing_opt_out_cannot_turn_unassociated_on() {
        for association in ALL {
            assert!(!store(false).association_enabled(association));
        }
    }
}
