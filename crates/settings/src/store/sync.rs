//! 云同步在设置页的投影：行内云标记（按键）与 Webhook 页的同步成员 / 待补填草稿。
//!
//! 数据只来自 agent：开关状态读 `SyncStatusDto.local_only_keys`，成员与待处理项读
//! `agent.sync.scope` / `agent.sync.pending`；同步状态（含待处理计数）变化后置为失效，由
//! 用到它的页面在下次渲染时重新拉取，不轮询。

use std::collections::{BTreeMap, HashMap};

use fluxdown_protocol::sync_collections::collection_scope_of;
use fluxdown_protocol::{
    RpcErrorData, SYNC_SETTING_SPECS, SettingOwner, SyncPendingDto, SyncPendingKind, SyncPrefer,
    SyncScopeDto, SyncScopeItemDto, SyncScopeItemState, SyncStatusDto, method,
};
use gpui::Context;
use serde_json::{Value, json};

use super::SettingsStore;
use crate::port::PortFuture;

/// 集合成员（订阅 / 端点 / 插件）在范围树里的状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyncMember {
    pub synced: bool,
    pub state: SyncScopeItemState,
    pub last_device: Option<String>,
}

/// 范围树与待处理项的最近一次快照。
#[derive(Default)]
pub(super) struct SyncMembers {
    members: HashMap<String, SyncMember>,
    pending: Vec<SyncPendingDto>,
    /// 加载时的同步状态；与当前状态不同即失效。
    loaded_for: Option<SyncStatusDto>,
    loading: bool,
}

impl SyncMembers {
    fn absorb(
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
            self.pending = pending;
        }
    }

    fn collect(&mut self, item: &SyncScopeItemDto) {
        for child in &item.children {
            self.members.insert(
                child.key.clone(),
                SyncMember {
                    synced: child.synced,
                    state: child.state,
                    last_device: child.last_device.clone(),
                },
            );
            self.collect(child);
        }
    }
}

/// 设置行里的键 → 同步目录键。偏好 / agent 键与目录键同名；daemon 键以 `storage_key`
/// 对应目录键；集合范围键与目录外的键没有对应（`None` = 行内不显示云标记）。
#[must_use]
pub(crate) fn catalog_key(key: &str) -> Option<&'static str> {
    SYNC_SETTING_SPECS
        .iter()
        .find(|spec| match spec.owner {
            SettingOwner::Daemon => spec.storage_key == key,
            SettingOwner::Agent | SettingOwner::Preferences => spec.key == key,
            SettingOwner::Excluded | SettingOwner::Collection => false,
        })
        .map(|spec| spec.key)
}

impl SettingsStore {
    /// 已登录且云同步开启：行内云标记与同步成员只在此时有意义。
    #[must_use]
    pub fn sync_active(&self) -> bool {
        self.session.is_some() && self.sync.enabled
    }

    /// 目录键在本设备的同步状态：`Some(true)` 同步中、`Some(false)` 本机专属、
    /// `None` = 未登录或未开启同步。
    #[must_use]
    pub fn sync_key_state(&self, key: &str) -> Option<bool> {
        self.sync_active()
            .then(|| !self.sync.local_only_keys.iter().any(|local| local == key))
    }

    /// 切换一个目录键；重新加入同步时 `prefer` 决定以哪一份为准。
    pub fn set_sync_local_only(
        &mut self,
        key: &'static str,
        local_only: bool,
        prefer: SyncPrefer,
        cx: &mut Context<Self>,
    ) {
        let prefer = match prefer {
            SyncPrefer::Cloud => "cloud",
            SyncPrefer::Local => "local",
        };
        self.call_with(
            "syncLocalOnly",
            method::AGENT_SYNC_SET_LOCAL_ONLY,
            json!({ "keys": [key], "localOnly": local_only, "prefer": prefer }),
            cx,
            // 结果状态经 `SyncChanged` 事件到达；失败由 `call_with` 记入页面错误。
            |_, _, _| {},
        );
    }

    /// 集合成员在最近一次范围树里的状态；未登录 / 未开启同步时没有成员。
    #[must_use]
    pub(crate) fn sync_member(&self, key: &str) -> Option<&SyncMember> {
        self.sync_active()
            .then(|| self.sync_members.members.get(key))
            .flatten()
    }

    /// 某个集合下待补填凭据的草稿（其他设备新增、本机缺凭据的成员）。
    #[must_use]
    pub(crate) fn sync_drafts(&self, scope: &str) -> Vec<SyncPendingDto> {
        if !self.sync_active() {
            return Vec::new();
        }
        self.sync_members
            .pending
            .iter()
            .filter(|item| {
                item.kind == SyncPendingKind::Credentials
                    && collection_scope_of(&item.key) == Some(scope)
            })
            .cloned()
            .collect()
    }

    /// 补填一条待处理项的凭据并创建成员（`agent.sync.acceptPending`）；结果由补填对话框处理，
    /// 成员与计数的变化经 `SyncChanged` 事件回到本页。
    pub(crate) fn accept_sync_pending(
        &self,
        id: &str,
        values: &BTreeMap<String, String>,
        action: Option<&str>,
    ) -> PortFuture<Value> {
        let mut params = json!({ "id": id, "values": values });
        if let Some(action) = action {
            params["action"] = json!(action);
        }
        self.port.call(method::AGENT_SYNC_ACCEPT_PENDING, params)
    }

    /// 成员 / 待处理快照是否需要（重新）拉取。
    #[must_use]
    pub(crate) fn sync_members_stale(&self) -> bool {
        self.sync_active()
            && !self.stale
            && !self.sync_members.loading
            && self.sync_members.loaded_for.as_ref() != Some(&self.sync)
    }

    pub(crate) fn load_sync_members(&mut self, cx: &mut Context<Self>) {
        if !self.sync_members_stale() {
            return;
        }
        self.sync_members.loading = true;
        let stamp = self.sync.clone();
        let scope = self.port.call(method::AGENT_SYNC_SCOPE, json!({}));
        let pending = self.port.call(method::AGENT_SYNC_PENDING, json!({}));
        cx.spawn(async move |this, cx| {
            let scope = scope.await;
            let pending = pending.await;
            let Ok(()) = this.update(cx, |this, cx| {
                this.sync_members.absorb(stamp, scope, pending);
                cx.notify();
            }) else {
                // 设置视图或窗口已释放，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }
}
