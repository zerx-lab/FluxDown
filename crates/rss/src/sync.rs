//! 订阅的云同步呈现：「已同步」标记，以及其他设备新增、本机缺凭据的订阅草稿（侧栏占位行 +
//! 补填表单）。数据只来自 agent（`agent.sync.scope` / `agent.sync.pending`）；同步状态变化后
//! 在下次渲染时重新拉取，不轮询。

use std::collections::HashMap;

use fluxdown_protocol::sync_collections::{RSS_SOURCES_SCOPE, collection_scope_of, member_key};
use fluxdown_protocol::{
    RpcErrorData, SyncPendingDto, SyncPendingKind, SyncScopeDto, SyncScopeItemDto, SyncStatusDto,
};
use fluxdown_ui_components::humanize_field;
use fluxdown_ui_i18n::Translator;
use gpui::SharedString;
use serde_json::Value;

/// 缺的凭据字段里的订阅地址：缺它时可声明「地址不含凭据」。
pub(crate) const URL_FIELD: &str = "url";
/// `agent.sync.acceptPending` 的 `action`：以补填的地址创建订阅并随订阅同步它。
pub(crate) const URL_NO_CREDENTIALS_ACTION: &str = "urlHasNoCredentials";

/// 凭据字段的显示名：订阅表单里已有的文案，其余由字段名推导。
pub(crate) fn field_label(translator: &Translator, name: &str) -> SharedString {
    let key = match name {
        "url" => Some("rssUrlLabel"),
        "cookies" => Some("rssCookiesLabel"),
        "proxy_url" => Some("rssProxyLabel"),
        "provider_config" => Some("rssProviderConfigLabel"),
        _ => None,
    };
    match key {
        Some(key) => SharedString::from(translator.text(key).to_owned()),
        None => SharedString::from(humanize_field(name)),
    }
}

/// 订阅在范围树里的同步状态。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SyncMember {
    pub synced: bool,
    /// 最近一次改动它的设备名。
    pub last_device: Option<String>,
}

/// 范围树与待处理项的最近一次快照，连同它对应的同步状态。
#[derive(Default)]
pub(crate) struct SyncProjection {
    status: SyncStatusDto,
    members: HashMap<String, SyncMember>,
    drafts: Vec<SyncPendingDto>,
    /// 拉取时的同步状态；与当前状态不同即失效。
    loaded_for: Option<SyncStatusDto>,
    loading: bool,
}

impl SyncProjection {
    pub(crate) fn set_status(&mut self, status: &SyncStatusDto) {
        self.status.clone_from(status);
    }

    /// 快照是否需要（重新）拉取：只在同步开启、本地服务在线且状态变过之后。
    #[must_use]
    pub(crate) fn needs_load(&self, offline: bool) -> bool {
        self.status.enabled
            && !offline
            && !self.loading
            && self.loaded_for.as_ref() != Some(&self.status)
    }

    /// 开始一次拉取，返回它对应的同步状态。
    pub(crate) fn begin_load(&mut self) -> SyncStatusDto {
        self.loading = true;
        self.status.clone()
    }

    pub(crate) fn absorb(
        &mut self,
        stamp: SyncStatusDto,
        scope: Result<Value, RpcErrorData>,
        pending: Result<Value, RpcErrorData>,
    ) {
        self.loading = false;
        // 任何一半失败（或形状不符）都保留上一份数据；同一状态下不再重试，状态变化后自然重新拉取。
        self.loaded_for = Some(stamp);
        let scope = scope
            .ok()
            .and_then(|value| serde_json::from_value::<SyncScopeDto>(value).ok());
        let pending = pending
            .ok()
            .and_then(|value| serde_json::from_value::<Vec<SyncPendingDto>>(value).ok());
        if let (Some(scope), Some(pending)) = (scope, pending) {
            self.members.clear();
            for group in &scope.groups {
                for item in &group.items {
                    self.collect(item);
                }
            }
            self.drafts = pending
                .into_iter()
                .filter(|item| {
                    item.kind == SyncPendingKind::Credentials
                        && collection_scope_of(&item.key) == Some(RSS_SOURCES_SCOPE)
                })
                .collect();
        }
    }

    fn collect(&mut self, item: &SyncScopeItemDto) {
        for child in &item.children {
            self.members.insert(
                child.key.clone(),
                SyncMember {
                    synced: child.synced,
                    last_device: child.last_device.clone(),
                },
            );
            self.collect(child);
        }
    }

    /// 订阅的同步状态；未开启同步时没有。
    #[must_use]
    pub(crate) fn member(&self, source_id: &str) -> Option<&SyncMember> {
        self.status
            .enabled
            .then(|| self.members.get(&member_key(RSS_SOURCES_SCOPE, source_id)))
            .flatten()
    }

    /// 待补填凭据的订阅草稿。
    #[must_use]
    pub(crate) fn drafts(&self) -> &[SyncPendingDto] {
        if self.status.enabled {
            &self.drafts
        } else {
            &[]
        }
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{
        ApplicationErrorCode, SyncScopeGroupDto, SyncScopeItemKind, SyncScopeItemState,
    };
    use serde_json::json;

    use super::*;

    fn enabled(revision: u64) -> SyncStatusDto {
        SyncStatusDto {
            enabled: true,
            revision,
            ..Default::default()
        }
    }

    fn scope_with(key: &str) -> Value {
        let member = SyncScopeItemDto {
            key: key.to_owned(),
            kind: SyncScopeItemKind::Member,
            label: "Feed".to_owned(),
            synced: true,
            default_synced: true,
            state: SyncScopeItemState::Synced,
            last_device: Some("Laptop".to_owned()),
            ..Default::default()
        };
        let collection = SyncScopeItemDto {
            key: RSS_SOURCES_SCOPE.to_owned(),
            kind: SyncScopeItemKind::Collection,
            synced: true,
            children: vec![member],
            ..Default::default()
        };
        let scope = SyncScopeDto {
            groups: vec![SyncScopeGroupDto {
                id: "rss".to_owned(),
                items: vec![collection],
            }],
        };
        serde_json::to_value(scope).unwrap_or_default()
    }

    fn pending(key: &str, kind: &str) -> Value {
        json!({ "id": format!("{kind}:{key}"), "kind": kind, "key": key, "label": "Feed" })
    }

    #[test]
    fn loads_once_per_status_and_only_while_sync_is_on() {
        let mut sync = SyncProjection::default();
        assert!(!sync.needs_load(false), "sync off: nothing to load");
        sync.set_status(&enabled(1));
        assert!(sync.needs_load(false));
        assert!(!sync.needs_load(true), "offline: keep the last snapshot");
        let stamp = sync.begin_load();
        assert!(!sync.needs_load(false), "a load is already running");
        sync.absorb(
            stamp,
            Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true)),
            Ok(json!([])),
        );
        assert!(!sync.needs_load(false), "a failed half is not retried");
        sync.set_status(&enabled(2));
        assert!(sync.needs_load(false), "a new status reloads");
    }

    #[test]
    fn members_and_credential_drafts_are_keyed_by_the_collection() {
        let feed = member_key(RSS_SOURCES_SCOPE, "feed");
        let hook = member_key("webhooks.endpoints", "hook");
        let mut sync = SyncProjection::default();
        sync.set_status(&enabled(1));
        let stamp = sync.begin_load();
        sync.absorb(
            stamp,
            Ok(scope_with(&feed)),
            Ok(json!([
                pending(&feed, "credentials"),
                pending(&hook, "credentials"),
                pending(&feed, "incoming"),
            ])),
        );
        assert_eq!(
            sync.member("feed"),
            Some(&SyncMember {
                synced: true,
                last_device: Some("Laptop".to_owned()),
            })
        );
        assert!(sync.member("other").is_none());
        assert_eq!(sync.drafts().len(), 1);
        assert_eq!(sync.drafts()[0].key, feed);
        // 关闭同步后旧快照不再显示。
        sync.set_status(&SyncStatusDto::default());
        assert!(sync.member("feed").is_none());
        assert!(sync.drafts().is_empty());
    }
}
