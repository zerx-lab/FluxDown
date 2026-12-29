//! 集合同步引擎:RSS 订阅 / Webhook 端点 / 插件安装 / 插件配置(设计 §2.3-§2.6)。
//!
//! 每个成员是独立同步键 `<范围键>.<成员段>`,线上值只含共享字段(凭据与设备字段不上云)。引擎按
//! 三方对账(云端基线 `sync_entries` / 影子 `SyncMemberRecord::shadow` / 本机当前投影)水位触发地
//! 做两件事:
//!
//! - 出站:当前投影 ≠ 影子即本机编辑,把差异按字段合并到基线上标脏;影子里有、本机已无的成员是删除
//!   (批量闸门之后才写墓碑);
//! - 入站:基线与本机不一致且本机无未推送编辑时,通过 [`Collection::apply`] 写回本机。新成员缺凭据 /
//!   缺插件 / 需确认时只记待处理草稿,不写本机。
//!
//! 引擎本身是同步纯规划(`plan_scope`)+ 结果收敛(`finish_scope`),I/O 全在 [`Collection`] 实现里。

pub(super) mod plugins;
pub(super) mod rss;
pub(super) mod webhooks;

use std::collections::{BTreeMap, BTreeSet};

use fluxdown_protocol::sync_collections::{
    PLUGIN_SETTINGS_SCOPE, PLUGINS_SCOPE, RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE,
    collection_scope_of, member_id_matches, member_key,
};
use fluxdown_protocol::{
    ApplicationErrorCode, RpcErrorData, SyncCollectionPolicyDto, SyncDeletes, SyncIncoming,
    SyncPendingKind, SyncScopeItemState,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::SyncItem;
use crate::daemon_client::DaemonClient;
use crate::state::{
    AgentState, HistoryRecord, MemberView, PendingRecord, SYNC_HISTORY_LIMIT, SyncMemberRecord,
};

/// 成员线上值的格式版本;读取侧只要求存在,未知字段原样保留。
pub(super) const WIRE_VERSION: u64 = 1;

/// 批量删除闸门:一次对账里同一集合的删除数超过该个数且占比超过 30% 时暂停。
const BULK_DELETE_MIN: usize = 3;
const BULK_DELETE_PERCENT: usize = 30;

/// 本机一个集合成员的观察结果。
#[derive(Clone, Debug)]
pub(super) struct LocalMember {
    pub id: String,
    pub label: String,
    /// 共享字段投影(含 `v` 与成员 id 字段;有未上云凭据时含 `needs` 数组)。缺席的字段表示「不可观察」,
    /// 不是「被删除」。
    pub shared: Map<String, Value>,
    pub status: MemberStatus,
    /// 值含不上云的凭据 / 设备字段。
    pub has_local_fields: bool,
    /// 插件等待权限授权(安装后保持禁用)。
    pub consent_pending: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MemberStatus {
    Syncable,
    /// 不可同步(本地包 / 开发模式):显示,但从不推送。
    Unsyncable(&'static str),
    /// 暂时不可观察(加载失败 / 被开发版覆盖):保持影子,不产生推送或墓碑,也不应用云端值。
    Unobservable,
}

/// 一次观察的结果。
#[derive(Clone, Debug, Default)]
pub(super) struct Observation {
    pub members: Vec<LocalMember>,
    /// `None`:本机缺席的已对账成员都算用户删除;`Some(ids)`:只有这些 id 的缺席是显式删除,其余算
    /// 「本机缺失」(按云端记录恢复,不推墓碑)。
    pub explicit_removals: Option<BTreeSet<String>>,
    /// 本机可用的订阅 provider id(仅 RSS)。
    pub providers: BTreeSet<String>,
    /// 本机已安装的插件 identity(仅插件集合)。
    pub installed: BTreeSet<String>,
}

/// 新成员(云端有、本机没有)的处理分类。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum NewMember {
    Ready,
    /// 缺凭据:`missing` 为线上值标注的、未上云的凭据字段。
    Credentials {
        missing: Vec<String>,
    },
    /// 订阅依赖本机没有的 provider 插件。
    NeedsPlugin,
    /// 暂时与本机无关(如本机没装对应插件的配置):不建草稿也不记状态。
    Skip,
}

/// 对本机执行的变更。
#[derive(Clone, Debug)]
pub(super) enum Op {
    /// 创建(`existing = false`)或更新成员。`credentials` 是用户补填的凭据字段(仅创建时)。
    Upsert {
        key: String,
        id: String,
        wire: Map<String, Value>,
        existing: bool,
        credentials: Map<String, Value>,
    },
    Remove {
        key: String,
        id: String,
    },
}

/// 一次本机变更的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Outcome {
    /// 已写入本机;`changed = false` 表示本机本就一致。
    Applied { changed: bool },
    /// 已创建 / 更新,但插件等待授权,保持禁用。
    ConsentPending,
    /// 暂时无法应用,下次对账再试(不退避报错)。
    Deferred,
    /// 本机无法应用(原因码,如 `needsAppUpdate`);基线不动。
    Unsupported(&'static str),
    /// 应用失败(网络 / daemon 拒绝);按退避重试。
    Failed(String),
}

#[derive(Debug)]
pub(super) enum CollectionError {
    /// daemon 缺这项功能(插件特性关闭等):集合标为「此设备不支持」。
    Unsupported,
    /// 暂时读不到本机状态:本轮不对账,不产生任何删除。
    Unavailable(String),
}

/// 集合实现调用 daemon 所需的上下文。
pub(super) struct Ctx<'a> {
    pub daemon: &'a dyn DaemonRpc,
    pub policy: SyncCollectionPolicyDto,
    /// 用户标记「地址不含凭据」的成员键。
    pub url_safe: &'a BTreeSet<String>,
    /// 本机产品版本:按它判断插件的 `minAppVersion`。
    pub app_version: &'a str,
    /// FluxCloud 私有插件安装入口(宿主未装配时为 `None`)。
    pub private: Option<&'a dyn PrivateInstaller>,
}

/// daemon JSON-RPC 入口(真实实现是 [`DaemonClient`];测试用脚本化假实现)。
#[async_trait::async_trait]
pub(super) trait DaemonRpc: Send + Sync {
    async fn rpc(&self, method: &str, params: Option<Value>) -> Result<Value, RpcErrorData>;
}

#[async_trait::async_trait]
impl DaemonRpc for DaemonClient {
    async fn rpc(&self, method: &str, params: Option<Value>) -> Result<Value, RpcErrorData> {
        self.call::<Value, Value>(method, params).await
    }
}

/// FluxCloud 私有目录的安装入口(`agent.privatePlugin.install` 路径:鉴权 + 票据 + 校验)。
#[async_trait::async_trait]
pub(super) trait PrivateInstaller: Send + Sync {
    /// 目录里该插件当前可装版本的条目;不在目录 / 无授权为 `Ok(None)`,未登录为 `Unauthorized`。
    async fn installable_entry(
        &self,
        identity: &str,
    ) -> Result<Option<fluxdown_protocol::MarketEntryDto>, RpcErrorData>;

    async fn install_entry(&self, identity: &str, version: &str) -> Result<(), RpcErrorData>;
}

/// 带类型的 daemon 调用:响应解码失败按内部错误处理。
pub(super) async fn rpc_typed<R: DeserializeOwned>(
    daemon: &dyn DaemonRpc,
    method: &str,
    params: Option<Value>,
) -> Result<R, RpcErrorData> {
    let value = daemon.rpc(method, params).await?;
    serde_json::from_value(value).map_err(|error| {
        tracing::warn!(method, %error, "daemon response did not match the expected shape");
        RpcErrorData::new(ApplicationErrorCode::Internal, false)
    })
}

/// daemon 缺这项功能(插件特性关闭 / 旧版 daemon 没有该方法)。
pub(super) fn is_unsupported(error: &RpcErrorData) -> bool {
    error.code == ApplicationErrorCode::Unsupported
}

#[async_trait::async_trait]
pub(super) trait Collection: Send + Sync {
    fn scope(&self) -> &'static str;

    /// 线上值里的成员 id。
    fn member_id(&self, wire: &Map<String, Value>) -> Option<String>;

    /// 线上值的显示名。
    fn wire_label(&self, wire: &Map<String, Value>) -> String;

    /// 创建成员所必需、由用户补填的凭据字段(缺任一则不能创建)。
    fn required_credentials(&self) -> &'static [&'static str] {
        &[]
    }

    /// 从线上值里移除凭据(有值的字段名记入 `needs`):关闭「同时同步凭据」时清除云端副本、待处理
    /// 草稿展示前脱敏。`url_safe`:成员被本机标记为「地址不含凭据」。返回是否改动了线上值。
    fn remove_credentials(&self, _wire: &mut Map<String, Value>, _url_safe: bool) -> bool {
        false
    }

    /// 云端新成员在「新成员先询问」策略下是否先进入待确认(配置类成员应用到本机已有对象,不算新增内容)。
    fn new_member_needs_approval(&self) -> bool {
        true
    }

    /// 读取本机成员(必须读到权威状态;读不到返回 `Err`,绝不返回空列表冒充)。
    async fn observe(&self, ctx: &Ctx<'_>) -> Result<Observation, CollectionError>;

    /// 云端新成员能否直接在本机创建。
    fn classify_new(&self, wire: &Map<String, Value>, obs: &Observation) -> NewMember;

    /// 把变更写进本机。
    async fn apply(&self, ctx: &Ctx<'_>, op: &Op) -> Outcome;
}

/// 全部集合(固定顺序:插件先于 RSS,订阅可依赖 provider 插件)。
pub(super) fn all() -> [&'static dyn Collection; 4] {
    [
        &plugins::Plugins,
        &plugins::PluginSettings,
        &rss::Rss,
        &webhooks::Webhooks,
    ]
}

pub(super) fn collection(scope: &str) -> Option<&'static dyn Collection> {
    all()
        .into_iter()
        .find(|collection| collection.scope() == scope)
}

/// 集合范围键对应的成员键。
#[must_use]
pub(super) fn key_for(scope: &str, id: &str) -> String {
    member_key(scope, id)
}

pub(super) fn is_collection_scope(key: &str) -> bool {
    matches!(
        key,
        RSS_SOURCES_SCOPE | WEBHOOK_ENDPOINTS_SCOPE | PLUGINS_SCOPE | PLUGIN_SETTINGS_SCOPE
    )
}

/// 对账模式。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Mode {
    Normal,
    /// 以本机覆盖云端:本机成员全量标脏,云端独有成员记删除。
    OverwriteCloud,
    /// 以云端恢复本机:忽略本机编辑,云端成员全量重新应用,本机独有成员记删除。
    RestoreFromCloud,
}

pub(super) struct PlanInput<'a> {
    pub scope: &'static str,
    pub col: &'a dyn Collection,
    pub obs: &'a Observation,
    pub policy: SyncCollectionPolicyDto,
    /// 本机编辑的编辑时刻(按 FluxCloud 时钟校正)。
    pub edited_at: i64,
    pub mode: Mode,
}

#[derive(Default)]
pub(super) struct Plan {
    pub ops: Vec<Op>,
    /// 出站产生了新的脏条目。
    pub dirtied: bool,
}

/// `cur` 相对 `shadow` 有本机改动的字段(递归对象);`cur` 缺席的字段不算改动。
pub(super) fn local_changed(shadow: &Value, cur: &Value) -> bool {
    let Value::Object(current) = cur else {
        return shadow != cur;
    };
    current.iter().any(|(key, value)| match shadow.get(key) {
        None => true,
        Some(previous) if value.is_object() && previous.is_object() => {
            local_changed(previous, value)
        }
        Some(previous) => previous != value,
    })
}

/// 把 `shadow → cur` 的本机改动按字段打到 `base` 上;没改动的字段保留 `base`。
pub(super) fn merge3(base: &Value, shadow: &Value, cur: &Value) -> Value {
    let Value::Object(current) = cur else {
        return cur.clone();
    };
    let mut merged = base.as_object().cloned().unwrap_or_default();
    for (key, value) in current {
        let previous = shadow.get(key);
        if previous == Some(value) {
            merged.entry(key.clone()).or_insert_with(|| value.clone());
        } else if value.is_object() && merged.get(key).is_some_and(Value::is_object) {
            let nested = merge3(
                merged.get(key).unwrap_or(&Value::Null),
                previous.unwrap_or(&Value::Null),
                value,
            );
            merged.insert(key.clone(), nested);
        } else {
            merged.insert(key.clone(), value.clone());
        }
    }
    Value::Object(merged)
}

/// 批量删除闸门:`removals` 个删除是否达到暂停阈值(> 3 且 > 总数的 30%)。
pub(super) fn bulk_gate(removals: usize, total: usize) -> bool {
    removals > BULK_DELETE_MIN
        && removals.saturating_mul(100) > total.saturating_mul(BULK_DELETE_PERCENT)
}

pub(super) fn pending_id(kind: SyncPendingKind, key: &str) -> String {
    let tag = match kind {
        SyncPendingKind::Credentials => "credentials",
        SyncPendingKind::Consent => "consent",
        SyncPendingKind::NeedsPlugin => "needsPlugin",
        SyncPendingKind::Incoming => "incoming",
        SyncPendingKind::BulkDelete => "bulkDelete",
    };
    format!("{tag}:{key}")
}

pub(super) fn bulk_pending_id(scope: &str, outbound: bool) -> String {
    format!("bulkDelete:{scope}:{}", if outbound { "out" } else { "in" })
}

pub(super) fn set_pending(state: &mut AgentState, record: PendingRecord) {
    let pending = &mut state.sync_collections.pending;
    if let Some(existing) = pending.iter_mut().find(|item| item.id == record.id) {
        *existing = record;
    } else {
        pending.push(record);
    }
}

pub(super) fn drop_pending(state: &mut AgentState, predicate: impl Fn(&PendingRecord) -> bool) {
    state
        .sync_collections
        .pending
        .retain(|item| !predicate(item));
}

pub(super) fn pending_for<'a>(
    state: &'a AgentState,
    kind: SyncPendingKind,
    key: &str,
) -> Option<&'a PendingRecord> {
    state
        .sync_collections
        .pending
        .iter()
        .find(|item| item.kind == kind && item.key == key)
}

/// 草稿的共享字段:线上值去掉格式版本、凭据清单与凭据本身(别的设备开启「同时同步凭据」时线上值带凭据)。
fn draft_fields(col: &dyn Collection, wire: &Map<String, Value>) -> Value {
    let mut fields = wire.clone();
    col.remove_credentials(&mut fields, false);
    fields.remove("v");
    fields.remove("needs");
    Value::Object(fields)
}

fn wire_needs(wire: &Map<String, Value>) -> Vec<String> {
    wire.get("needs")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// 线上值里有非空值的字段(空串 / 空对象 / `null` 都算没有:上传方没有这项凭据,不清掉接收方的)。
pub(super) fn has_value(wire: &Map<String, Value>, name: &str) -> bool {
    match wire.get(name) {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Object(object)) => !object.is_empty(),
        Some(_) => true,
    }
}

/// 新成员还缺的凭据:`needs` 里列出、线上值又没带(开启「同时同步凭据」的设备会带上)的字段。
pub(super) fn missing_credentials(wire: &Map<String, Value>) -> Vec<String> {
    wire_needs(wire)
        .into_iter()
        .filter(|name| !has_value(wire, name))
        .collect()
}

/// 从线上值移除字段 `names`;有值的字段名并入 `needs`。返回是否改动。
pub(super) fn withhold(wire: &mut Map<String, Value>, names: &[&str]) -> bool {
    let mut needs: BTreeSet<String> = wire_needs(wire).into_iter().collect();
    let mut changed = false;
    for name in names {
        let had_value = has_value(wire, name);
        if wire.remove(*name).is_some() {
            changed = true;
            if had_value {
                needs.insert((*name).to_owned());
            }
        }
    }
    if changed {
        wire.insert(
            "needs".to_owned(),
            Value::Array(needs.into_iter().map(Value::from).collect()),
        );
    }
    changed
}

/// 关闭「同时同步凭据」:从该集合的云端条目里移除凭据并标脏推送。返回是否有条目被改动。
///
/// 仅本机的成员不接收云端更新,手里的值可能已经过时,推回去会盖掉别的设备的改动:只记下这个集合,
/// 等下一轮整拉取得现值再去凭据(见 [`withhold_purging`])。调用方须与同步轮次串行。
pub(super) fn purge_credentials(state: &mut AgentState, scope: &str, edited_at: i64) -> bool {
    let Some(col) = collection(scope) else {
        return false;
    };
    if state.sync_is_local(scope)
        || state
            .sync_choices
            .iter()
            .any(|(key, synced)| !synced && collection_scope_of(key) == Some(scope))
    {
        state.sync_collections.purging.insert(scope.to_owned());
        state.reset_sync_watermark();
    }
    let keys: Vec<String> = state
        .sync_entries
        .iter()
        .filter(|(key, entry)| {
            collection_scope_of(key) == Some(scope) && !entry.deleted && !state.sync_is_local(key)
        })
        .map(|(key, _)| key.clone())
        .collect();
    let mut purged = false;
    for key in keys {
        let url_safe = state.sync_url_safe.contains(&key);
        let Some(entry) = state.sync_entries.get_mut(&key) else {
            continue;
        };
        let Some(wire) = entry.value.as_object_mut() else {
            continue;
        };
        if col.remove_credentials(wire, url_safe) {
            entry.dirty = true;
            entry.edited_at_ms = Some(edited_at);
            purged = true;
        }
    }
    purged
}

/// 集合正在清凭据时,去掉拉取到的成员现值里的凭据。返回是否去掉了内容:去掉了就要推回云端。
pub(super) fn withhold_purging(state: &AgentState, item: &mut SyncItem) -> bool {
    let Some(scope) = collection_scope_of(&item.key) else {
        return false;
    };
    if item.deleted || !state.sync_collections.purging.contains(scope) {
        return false;
    }
    let url_safe = state.sync_url_safe.contains(&item.key);
    collection(scope)
        .zip(item.value.as_object_mut())
        .is_some_and(|(col, wire)| col.remove_credentials(wire, url_safe))
}

/// 引擎的出站 + 入站规划(同步,只改状态,不做 I/O)。
pub(super) fn plan_scope(state: &mut AgentState, input: &PlanInput<'_>) -> Plan {
    let scope = input.scope;
    let col = input.col;
    let mode = input.mode;
    let mut plan = Plan::default();
    let in_scope = |key: &str| collection_scope_of(key) == Some(scope);

    let local: BTreeMap<String, &LocalMember> = input
        .obs
        .members
        .iter()
        .map(|member| (key_for(scope, &member.id), member))
        .collect();
    state.sync_runtime.members.retain(|key, _| !in_scope(key));

    // ---- 出站:本机成员 ----
    for (key, member) in &local {
        let mut view = MemberView {
            label: member.label.clone(),
            state: SyncScopeItemState::Synced,
            reason: None,
            has_local_fields: member.has_local_fields,
        };
        match member.status {
            MemberStatus::Unsyncable(reason) => {
                view.state = SyncScopeItemState::Unsyncable;
                view.reason = Some(reason.to_owned());
                state.sync_runtime.members.insert(key.clone(), view);
                continue;
            }
            MemberStatus::Unobservable => {
                state.sync_runtime.members.insert(key.clone(), view);
                continue;
            }
            MemberStatus::Syncable => {}
        }
        if state.sync_is_local(key) {
            view.state = SyncScopeItemState::Local;
            state.sync_runtime.members.insert(key.clone(), view);
            continue;
        }
        let cur = Value::Object(member.shared.clone());
        let keep_local = state.sync_collections.keep_local.contains(scope)
            || state.sync_collections.keep_local.contains(key.as_str());
        match mode {
            Mode::RestoreFromCloud => {}
            Mode::OverwriteCloud => {
                let entry = state.sync_entries.entry(key.clone()).or_default();
                entry.value = cur.clone();
                entry.deleted = false;
                entry.dirty = true;
                entry.edited_at_ms = Some(input.edited_at);
                let record = state
                    .sync_collections
                    .members
                    .entry(key.clone())
                    .or_default();
                record.shadow = cur;
                record.adopt_next = false;
                plan.dirtied = true;
            }
            Mode::Normal if keep_local => {
                // 「以本机为准」重新加入同步:本机字段压过云端值(云端独有字段保留),以当前时刻标脏推送;
                // 云端独有的成员不动。
                let base = state
                    .sync_entries
                    .get(key)
                    .filter(|entry| !entry.deleted)
                    .map_or(Value::Null, |entry| entry.value.clone());
                let shadow = state
                    .sync_collections
                    .members
                    .get(key)
                    .map_or(Value::Null, |record| record.shadow.clone());
                let mut merged = merge3(&base, &Value::Null, &cur);
                strip_withheld(&mut merged, &shadow, &cur);
                let entry = state.sync_entries.entry(key.clone()).or_default();
                if merged != base {
                    entry.value = merged;
                    entry.deleted = false;
                    entry.dirty = true;
                    entry.edited_at_ms = Some(input.edited_at);
                    plan.dirtied = true;
                }
                let applied_version = entry.version;
                state.sync_collections.members.insert(
                    key.clone(),
                    SyncMemberRecord {
                        shadow: cur,
                        adopt_next: false,
                        applied_version,
                    },
                );
            }
            Mode::Normal => {
                match state.sync_collections.members.get_mut(key) {
                    None => {
                        let in_cloud = state
                            .sync_entries
                            .get(key)
                            .is_some_and(|entry| !entry.deleted);
                        if !in_cloud {
                            let entry = state.sync_entries.entry(key.clone()).or_default();
                            entry.value = cur.clone();
                            entry.deleted = false;
                            entry.dirty = true;
                            entry.edited_at_ms = Some(input.edited_at);
                            state.sync_collections.members.insert(
                                key.clone(),
                                SyncMemberRecord {
                                    shadow: cur,
                                    adopt_next: false,
                                    applied_version: 0,
                                },
                            );
                            plan.dirtied = true;
                        }
                    }
                    Some(record) => {
                        let cloud = state.sync_entries.get(key).filter(|entry| !entry.deleted);
                        let backfill_position = if scope == RSS_SOURCES_SCOPE {
                            rss::reconcile_position(record, cloud, &member.shared)
                        } else {
                            None
                        };
                        let local_edit = !record.adopt_next && local_changed(&record.shadow, &cur);
                        let merged = if local_edit {
                            let base = cloud.map_or(&Value::Null, |entry| &entry.value);
                            let mut merged = merge3(base, &record.shadow, &cur);
                            strip_withheld(&mut merged, &record.shadow, &cur);
                            Some(merged)
                        } else if let Some(position) = backfill_position
                            && let Some(mut wire) =
                                cloud.and_then(|entry| entry.value.as_object()).cloned()
                        {
                            wire.insert("position".to_owned(), Value::from(position));
                            Some(Value::Object(wire))
                        } else {
                            None
                        };
                        let dirtied = merged.is_some();
                        if let Some(merged) = merged {
                            let entry = state.sync_entries.entry(key.clone()).or_default();
                            entry.value = merged;
                            entry.deleted = false;
                            if local_edit {
                                entry.edited_at_ms = Some(input.edited_at);
                            } else if !entry.dirty {
                                // 补齐顺序不能在并发时盖掉其他设备的真实编辑。
                                entry.edited_at_ms = None;
                            }
                            entry.dirty = true;
                            plan.dirtied = true;
                        }
                        if dirtied || record.adopt_next {
                            record.shadow = cur;
                            record.adopt_next = false;
                        }
                    }
                }
            }
        }
        view.state = if state.sync_entries.get(key).is_some_and(|entry| entry.dirty) {
            SyncScopeItemState::Dirty
        } else {
            SyncScopeItemState::Synced
        };
        state.sync_runtime.members.insert(key.clone(), view);
    }

    // ---- 出站:本机已无的成员 ----
    let mut held = BTreeSet::new();
    let mut missing = BTreeSet::new();
    drop_pending(state, |item| {
        item.kind == SyncPendingKind::BulkDelete && item.id == bulk_pending_id(scope, true)
    });
    if mode != Mode::RestoreFromCloud {
        let absent: Vec<(String, String, String)> = state
            .sync_collections
            .members
            .iter()
            .filter(|(key, record)| {
                in_scope(key)
                    && !local.contains_key(key.as_str())
                    && !state.sync_is_local(key)
                    && record.shadow.is_object()
            })
            .filter_map(|(key, record)| {
                let object = record.shadow.as_object()?;
                let id = col.member_id(object)?;
                Some((key.clone(), id, col.wire_label(object)))
            })
            .collect();
        let mut removals = Vec::new();
        for (key, id, label) in absent {
            let explicit = input
                .obs
                .explicit_removals
                .as_ref()
                .is_none_or(|ids| ids.contains(&id));
            if explicit {
                removals.push((key, label));
            } else {
                // 本机缺失(不是用户删除):丢弃影子,按云端记录恢复,不推墓碑。
                state.sync_collections.members.remove(&key);
                missing.insert(key);
            }
        }
        if mode == Mode::OverwriteCloud {
            // 以本机覆盖云端:云端独有的成员(本机没有、也没有对账记录)记删除。
            let cloud_only: Vec<(String, String)> = state
                .sync_entries
                .iter()
                .filter(|(key, entry)| {
                    in_scope(key)
                        && !entry.deleted
                        && !local.contains_key(key.as_str())
                        && !state.sync_is_local(key)
                        && !removals.iter().any(|(existing, _)| existing == *key)
                        && !missing.contains(key.as_str())
                })
                .filter_map(|(key, entry)| {
                    let object = entry.value.as_object()?;
                    Some((key.clone(), col.wire_label(object)))
                })
                .collect();
            removals.extend(cloud_only);
        }
        let total = state
            .sync_collections
            .members
            .keys()
            .chain(
                state
                    .sync_entries
                    .iter()
                    .filter(|(_, entry)| !entry.deleted)
                    .map(|(key, _)| key),
            )
            .filter(|key| in_scope(key))
            .collect::<BTreeSet<_>>()
            .len();
        if bulk_gate(removals.len(), total) {
            for (key, _) in &removals {
                held.insert(key.clone());
            }
            set_pending(
                state,
                PendingRecord {
                    id: bulk_pending_id(scope, true),
                    kind: SyncPendingKind::BulkDelete,
                    key: scope.to_owned(),
                    label: scope.to_owned(),
                    missing_fields: Vec::new(),
                    fields: Value::Null,
                    members: removals.iter().map(|(_, label)| label.clone()).collect(),
                    member_keys: removals.iter().map(|(key, _)| key.clone()).collect(),
                    outbound: true,
                    source_device: None,
                    wire: Value::Null,
                },
            );
        } else {
            for (key, _) in removals {
                mark_deleted(state, &key, input.edited_at);
                plan.dirtied = true;
            }
        }
    }

    // ---- 入站 ----
    let cloud_keys: Vec<String> = state
        .sync_entries
        .keys()
        .filter(|key| in_scope(key))
        .cloned()
        .collect();
    let mut inbound_removals: Vec<(String, String, String)> = Vec::new();
    for key in &cloud_keys {
        if state.sync_is_local(key) {
            continue;
        }
        let Some(entry) = state.sync_entries.get(key).cloned() else {
            continue;
        };
        if entry.dirty && mode != Mode::RestoreFromCloud {
            continue;
        }
        if entry.deleted {
            drop_pending(state, |item| {
                item.key == *key && item.kind != SyncPendingKind::BulkDelete
            });
            match local.get(key) {
                Some(member)
                    if member.status == MemberStatus::Syncable
                        && (mode == Mode::RestoreFromCloud
                            || state.sync_collections.members.contains_key(key)) =>
                {
                    inbound_removals.push((key.clone(), member.id.clone(), member.label.clone()));
                }
                Some(_) => {}
                None => {
                    state.sync_collections.members.remove(key);
                }
            }
            continue;
        }
        let Some(wire) = entry.value.as_object().cloned() else {
            continue;
        };
        let Some(id) = col.member_id(&wire).filter(|id| member_id_matches(key, id)) else {
            tracing::warn!(key = %key, "skipping synced collection member with a mismatched id");
            continue;
        };
        if let Some(member) = local.get(key) {
            drop_pending(state, |item| {
                item.key == *key
                    && matches!(
                        item.kind,
                        SyncPendingKind::Credentials
                            | SyncPendingKind::Incoming
                            | SyncPendingKind::NeedsPlugin
                    )
            });
            if member.status != MemberStatus::Syncable {
                continue;
            }
            let consent_resolved = pending_for(state, SyncPendingKind::Consent, key).is_some()
                && !member.consent_pending;
            if consent_resolved {
                drop_pending(state, |item| {
                    item.kind == SyncPendingKind::Consent && item.key == *key
                });
            }
            let stale = state
                .sync_collections
                .members
                .get(key)
                .is_none_or(|record| record.applied_version != entry.version);
            if mode == Mode::RestoreFromCloud || stale || consent_resolved {
                plan.ops.push(Op::Upsert {
                    key: key.clone(),
                    id,
                    wire,
                    existing: true,
                    credentials: Map::new(),
                });
            }
            continue;
        }
        if held.contains(key) {
            continue;
        }
        if missing.contains(key) {
            plan.ops.push(Op::Upsert {
                key: key.clone(),
                id,
                wire,
                existing: false,
                credentials: Map::new(),
            });
            continue;
        }
        plan_new_member(state, input, key, id, wire, &entry.last_device, &mut plan);
    }

    // 以云端恢复本机:本机有、云端没有(或云端已删)的成员记删除。
    if mode == Mode::RestoreFromCloud {
        for (key, member) in &local {
            if member.status != MemberStatus::Syncable || state.sync_is_local(key) {
                continue;
            }
            let in_cloud = state
                .sync_entries
                .get(key)
                .is_some_and(|entry| !entry.deleted);
            if !in_cloud
                && !inbound_removals
                    .iter()
                    .any(|(existing, _, _)| existing == key)
            {
                inbound_removals.push((key.clone(), member.id.clone(), member.label.clone()));
            }
        }
    }

    // 入站删除:跟随 / 保留 / 闸门。
    drop_pending(state, |item| {
        item.kind == SyncPendingKind::BulkDelete && item.id == bulk_pending_id(scope, false)
    });
    if !inbound_removals.is_empty() {
        if input.policy.deletes == SyncDeletes::Keep && mode == Mode::Normal {
            for (key, _, _) in &inbound_removals {
                state.sync_choices.insert(key.clone(), false);
            }
        } else if bulk_gate(inbound_removals.len(), local.len()) {
            set_pending(
                state,
                PendingRecord {
                    id: bulk_pending_id(scope, false),
                    kind: SyncPendingKind::BulkDelete,
                    key: scope.to_owned(),
                    label: scope.to_owned(),
                    missing_fields: Vec::new(),
                    fields: Value::Null,
                    members: inbound_removals
                        .iter()
                        .map(|(_, _, label)| label.clone())
                        .collect(),
                    member_keys: inbound_removals
                        .iter()
                        .map(|(key, _, _)| key.clone())
                        .collect(),
                    outbound: false,
                    source_device: None,
                    wire: Value::Null,
                },
            );
        } else {
            for (key, id, _) in inbound_removals {
                plan.ops.push(Op::Remove { key, id });
            }
        }
    }

    // 过期的待处理草稿:云端已无 / 本机已有。
    let stale_keys: Vec<String> = state
        .sync_collections
        .pending
        .iter()
        .filter(|item| {
            in_scope(&item.key)
                && matches!(
                    item.kind,
                    SyncPendingKind::Credentials
                        | SyncPendingKind::Incoming
                        | SyncPendingKind::NeedsPlugin
                )
        })
        .filter(|item| {
            local.contains_key(item.key.as_str())
                || state
                    .sync_entries
                    .get(&item.key)
                    .is_none_or(|entry| entry.deleted)
        })
        .map(|item| item.key.clone())
        .collect();
    drop_pending(state, |item| {
        stale_keys.contains(&item.key)
            && matches!(
                item.kind,
                SyncPendingKind::Credentials
                    | SyncPendingKind::Incoming
                    | SyncPendingKind::NeedsPlugin
            )
    });
    let consent_gone: Vec<String> = state
        .sync_collections
        .pending
        .iter()
        .filter(|item| {
            item.kind == SyncPendingKind::Consent
                && in_scope(&item.key)
                && !local.contains_key(item.key.as_str())
        })
        .map(|item| item.key.clone())
        .collect();
    drop_pending(state, |item| {
        item.kind == SyncPendingKind::Consent && consent_gone.contains(&item.key)
    });

    // 有待处理项的本机成员 / 云端成员视图。
    let pending_views: Vec<(String, String, SyncPendingKind, String)> = state
        .sync_collections
        .pending
        .iter()
        .filter(|item| in_scope(&item.key) && item.kind != SyncPendingKind::BulkDelete)
        .map(|item| {
            (
                item.key.clone(),
                item.label.clone(),
                item.kind,
                item.id.clone(),
            )
        })
        .collect();
    for (key, label, kind, _) in pending_views {
        let reason = match kind {
            SyncPendingKind::Credentials => "credentials",
            SyncPendingKind::Consent => "consent",
            SyncPendingKind::NeedsPlugin => "needsPlugin",
            SyncPendingKind::Incoming => "incoming",
            SyncPendingKind::BulkDelete => continue,
        };
        let has_local_fields = kind == SyncPendingKind::Credentials;
        let view = state
            .sync_runtime
            .members
            .entry(key)
            .or_insert_with(|| MemberView {
                label,
                state: SyncScopeItemState::Pending,
                reason: None,
                has_local_fields,
            });
        view.state = SyncScopeItemState::Pending;
        view.reason = Some(reason.to_owned());
    }

    // 「以本机为准」只作用一轮对账。
    state
        .sync_collections
        .keep_local
        .retain(|key| key != scope && !in_scope(key));

    if scope == RSS_SOURCES_SCOPE {
        // 先应用已知位置，再把缺位置的旧订阅追加到列表末尾。
        plan.ops.sort_by_key(rss::creates_without_position);
    }

    state.refresh_sync_projection();
    plan
}

pub(super) fn mark_deleted(state: &mut AgentState, key: &str, edited_at: i64) {
    let entry = state.sync_entries.entry(key.to_owned()).or_default();
    entry.value = Value::Null;
    entry.deleted = true;
    entry.dirty = true;
    entry.edited_at_ms = Some(edited_at);
    state.sync_collections.members.remove(key);
}

/// 线上值不得带出本机「新近」未上云的凭据字段:本机值刚变成凭据(地址换成带令牌的、「地址不含凭据」
/// 标记被撤销)时,云端残留的旧值随这次推送清掉。影子里本就未上云的字段不动--云端那份可能来自开启
/// 「同时同步凭据」的其他设备。
fn strip_withheld(merged: &mut Value, shadow: &Value, current: &Value) {
    let needs_of = |value: &Value| -> BTreeSet<String> {
        value
            .get("needs")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let Some(object) = merged.as_object_mut() else {
        return;
    };
    let before = needs_of(shadow);
    for name in needs_of(current).difference(&before) {
        object.remove(name);
    }
}

/// 把一个本机没有的云端成员按「新成员」流程走一遍(撤销删除记录时用):能直接创建则产生创建操作,
/// 缺凭据 / 缺插件则写待处理草稿。
pub(super) fn plan_restored_member(
    state: &mut AgentState,
    input: &PlanInput<'_>,
    key: &str,
    wire: Map<String, Value>,
) -> Plan {
    let mut plan = Plan::default();
    if let Some(id) = input
        .col
        .member_id(&wire)
        .filter(|id| member_id_matches(key, id))
    {
        let last_device = state
            .sync_entries
            .get(key)
            .and_then(|entry| entry.last_device.clone());
        plan_new_member(state, input, key, id, wire, &last_device, &mut plan);
    }
    state.refresh_sync_projection();
    plan
}

/// 新成员:按入站策略 / 凭据 / provider 分类,写待处理或产生创建操作。
fn plan_new_member(
    state: &mut AgentState,
    input: &PlanInput<'_>,
    key: &str,
    id: String,
    wire: Map<String, Value>,
    last_device: &Option<String>,
    plan: &mut Plan,
) {
    let label = input.col.wire_label(&wire);
    let source_device = last_device
        .as_deref()
        .and_then(|device| state.sync_runtime.device_names.get(device).cloned());
    // 已有补填草稿说明新成员早先已被接受(或策略不需确认):不再回到「新成员先询问」,下面按云端
    // 当前值重新分类,草稿随之刷新。
    let has_draft = pending_for(state, SyncPendingKind::Credentials, key).is_some();
    let accepted = state.sync_runtime.accepted.contains(key);
    if input.policy.incoming == SyncIncoming::Ask
        && input.col.new_member_needs_approval()
        && !accepted
        && !has_draft
    {
        if pending_for(state, SyncPendingKind::Incoming, key).is_none() {
            set_pending(
                state,
                PendingRecord {
                    id: pending_id(SyncPendingKind::Incoming, key),
                    kind: SyncPendingKind::Incoming,
                    key: key.to_owned(),
                    label,
                    missing_fields: Vec::new(),
                    fields: draft_fields(input.col, &wire),
                    members: Vec::new(),
                    member_keys: Vec::new(),
                    outbound: false,
                    source_device,
                    wire: Value::Object(wire),
                },
            );
        }
        return;
    }
    drop_pending(state, |item| {
        item.key == key
            && matches!(
                item.kind,
                SyncPendingKind::Incoming | SyncPendingKind::NeedsPlugin
            )
    });
    let verdict = input.col.classify_new(&wire, input.obs);
    if !matches!(verdict, NewMember::Credentials { .. }) {
        drop_pending(state, |item| {
            item.key == key && item.kind == SyncPendingKind::Credentials
        });
    }
    match verdict {
        NewMember::Ready => plan.ops.push(Op::Upsert {
            key: key.to_owned(),
            id,
            wire,
            existing: false,
            credentials: Map::new(),
        }),
        NewMember::Credentials { missing } => {
            set_pending(
                state,
                PendingRecord {
                    id: pending_id(SyncPendingKind::Credentials, key),
                    kind: SyncPendingKind::Credentials,
                    key: key.to_owned(),
                    label,
                    missing_fields: missing,
                    fields: draft_fields(input.col, &wire),
                    members: Vec::new(),
                    member_keys: Vec::new(),
                    outbound: false,
                    source_device,
                    wire: Value::Object(wire),
                },
            );
        }
        NewMember::NeedsPlugin => set_pending(
            state,
            PendingRecord {
                id: pending_id(SyncPendingKind::NeedsPlugin, key),
                kind: SyncPendingKind::NeedsPlugin,
                key: key.to_owned(),
                label,
                missing_fields: Vec::new(),
                fields: draft_fields(input.col, &wire),
                members: Vec::new(),
                member_keys: Vec::new(),
                outbound: false,
                source_device,
                wire: Value::Object(wire),
            },
        ),
        NewMember::Skip => {}
    }
}

/// 一轮对账的汇总(通知 / 退避用)。
#[derive(Debug, Default)]
pub(super) struct ScopeSummary {
    /// 自动安装的插件显示名(按来源设备分组)。
    pub installed: BTreeMap<String, Vec<String>>,
    pub removed: Vec<String>,
    /// 有操作失败或被推迟,应退避重试。
    pub retry: bool,
}

/// 把执行结果收敛进状态:影子、已应用版本、待处理、变更记录。
pub(super) fn finish_scope(
    state: &mut AgentState,
    scope: &'static str,
    col: &dyn Collection,
    ops: &[Op],
    outcomes: Vec<Outcome>,
    now_ms: i64,
    summary: &mut ScopeSummary,
) {
    for (op, outcome) in ops.iter().zip(outcomes) {
        match (op, outcome) {
            (
                Op::Upsert {
                    key,
                    id: _,
                    wire,
                    existing,
                    ..
                },
                outcome @ (Outcome::Applied { .. } | Outcome::ConsentPending),
            ) => {
                let changed = !matches!(outcome, Outcome::Applied { changed: false });
                let version = state.sync_entries.get(key).map_or(0, |entry| entry.version);
                let last_device = state
                    .sync_entries
                    .get(key)
                    .and_then(|entry| entry.last_device.clone());
                let device_name = last_device
                    .as_deref()
                    .and_then(|device| state.sync_runtime.device_names.get(device).cloned());
                state.sync_collections.members.insert(
                    key.clone(),
                    SyncMemberRecord {
                        shadow: Value::Object(wire.clone()),
                        adopt_next: true,
                        applied_version: version,
                    },
                );
                let label = col.wire_label(wire);
                state.sync_runtime.accepted.remove(key);
                if matches!(outcome, Outcome::ConsentPending) {
                    set_pending(
                        state,
                        PendingRecord {
                            id: pending_id(SyncPendingKind::Consent, key),
                            kind: SyncPendingKind::Consent,
                            key: key.clone(),
                            label: label.clone(),
                            missing_fields: Vec::new(),
                            fields: draft_fields(col, wire),
                            members: Vec::new(),
                            member_keys: Vec::new(),
                            outbound: false,
                            source_device: device_name.clone(),
                            wire: Value::Object(wire.clone()),
                        },
                    );
                }
                drop_pending(state, |item| {
                    item.key == *key
                        && matches!(
                            item.kind,
                            SyncPendingKind::Credentials
                                | SyncPendingKind::Incoming
                                | SyncPendingKind::NeedsPlugin
                        )
                });
                if changed {
                    push_history(
                        state,
                        HistoryRecord {
                            id: uuid::Uuid::new_v4().to_string(),
                            key: key.clone(),
                            label: label.clone(),
                            change: if *existing { "changed" } else { "added" }.to_owned(),
                            device_name: device_name.clone(),
                            at_unix_ms: now_ms,
                            revertible: false,
                            previous: None,
                        },
                    );
                    if scope == PLUGINS_SCOPE && !*existing {
                        summary
                            .installed
                            .entry(device_name.unwrap_or_default())
                            .or_default()
                            .push(label);
                    }
                }
            }
            (Op::Upsert { key, .. }, Outcome::Unsupported(reason)) => {
                let label = state
                    .sync_runtime
                    .members
                    .get(key)
                    .map_or_else(|| key.clone(), |view| view.label.clone());
                state.sync_runtime.members.insert(
                    key.clone(),
                    MemberView {
                        label,
                        state: SyncScopeItemState::Unsupported,
                        reason: Some(reason.to_owned()),
                        has_local_fields: false,
                    },
                );
            }
            (Op::Upsert { key, .. }, Outcome::Deferred) => {
                tracing::debug!(key = %key, "deferring synced member until the next reconcile");
            }
            (Op::Upsert { key, .. }, Outcome::Failed(reason)) => {
                tracing::warn!(key = %key, reason = %reason, "applying a synced member failed");
                summary.retry = true;
            }
            (Op::Remove { key, id: _ }, Outcome::Applied { .. }) => {
                let previous = state
                    .sync_collections
                    .members
                    .remove(key)
                    .map(|record| record.shadow);
                let last_device = state
                    .sync_entries
                    .get(key)
                    .and_then(|entry| entry.last_device.clone());
                let device_name = last_device
                    .as_deref()
                    .and_then(|device| state.sync_runtime.device_names.get(device).cloned());
                let label = previous
                    .as_ref()
                    .and_then(Value::as_object)
                    .map(|object| col.wire_label(object))
                    .unwrap_or_else(|| key.clone());
                state.sync_runtime.members.remove(key);
                push_history(
                    state,
                    HistoryRecord {
                        id: uuid::Uuid::new_v4().to_string(),
                        key: key.clone(),
                        label: label.clone(),
                        change: "removed".to_owned(),
                        device_name,
                        at_unix_ms: now_ms,
                        revertible: previous.is_some(),
                        previous,
                    },
                );
                summary.removed.push(label);
            }
            (Op::Remove { key, .. }, Outcome::Failed(reason)) => {
                tracing::warn!(key = %key, reason = %reason, "removing a synced member failed");
                summary.retry = true;
            }
            (Op::Remove { .. }, _) => {}
        }
    }
    state.refresh_sync_projection();
}

/// 把 daemon 读取失败映射为集合错误:缺功能 → 不支持;其他 → 本轮不对账。
pub(super) fn observe_error(what: &str, error: &RpcErrorData) -> CollectionError {
    if is_unsupported(error) {
        CollectionError::Unsupported
    } else {
        CollectionError::Unavailable(format!("{what}: {:?}", error.code))
    }
}

/// 对象里的字符串字段;缺失 / 类型不符为空串。
pub(super) fn text<'a>(map: &'a Map<String, Value>, key: &str) -> &'a str {
    map.get(key).and_then(Value::as_str).unwrap_or("")
}

fn same_kind(left: &Value, right: &Value) -> bool {
    matches!(
        (left, right),
        (Value::Bool(_), Value::Bool(_))
            | (Value::String(_), Value::String(_))
            | (Value::Number(_), Value::Number(_))
            | (Value::Array(_), Value::Array(_))
            | (Value::Object(_), Value::Object(_))
    )
}

/// 本机对象 → 线上对象:按 `(线上名, 本机名)` 表复制存在的字段。
pub(super) fn project(source: &Map<String, Value>, fields: &[(&str, &str)]) -> Map<String, Value> {
    let mut wire = Map::new();
    for (wire_name, local_name) in fields {
        if let Some(value) = source.get(*local_name) {
            wire.insert((*wire_name).to_owned(), value.clone());
        }
    }
    wire
}

/// 线上对象 → 本机对象:按表覆盖;类型与本机现值不一致的字段当毒值丢弃。返回是否有实际改动。
pub(super) fn overlay(
    target: &mut Map<String, Value>,
    fields: &[(&str, &str)],
    wire: &Map<String, Value>,
) -> bool {
    let mut changed = false;
    for (wire_name, local_name) in fields {
        let Some(value) = wire.get(*wire_name) else {
            continue;
        };
        if target
            .get(*local_name)
            .is_some_and(|current| !same_kind(current, value))
        {
            continue;
        }
        if target.get(*local_name) != Some(value) {
            target.insert((*local_name).to_owned(), value.clone());
            changed = true;
        }
    }
    changed
}

/// 地址的 `host[:port]`(去掉 scheme / 账号 / 路径 / 查询);只用于显示名,绝不含凭据。
pub(super) fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
        .to_owned()
}

/// 线上字段 `needs`(未上云的凭据字段名)的稳定写法:去重排序。空也写成空数组:清除凭据后云端的旧
/// 清单才会随本机编辑一起收敛,新设备不再被要求补填已不存在的凭据。
pub(super) fn set_needs(shared: &mut Map<String, Value>, needs: BTreeSet<&str>) {
    shared.insert(
        "needs".to_owned(),
        Value::Array(needs.into_iter().map(Value::from).collect()),
    );
}

/// 用户补填的凭据字段(只取非空字符串)。
pub(super) fn credential<'a>(credentials: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    credentials
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

pub(super) fn failed(what: &str, error: &RpcErrorData) -> Outcome {
    Outcome::Failed(format!("{what}: {:?}", error.code))
}

/// 追加一条变更记录(最新在前,最多 [`SYNC_HISTORY_LIMIT`] 条)。
pub(super) fn push_history(state: &mut AgentState, record: HistoryRecord) {
    let history = &mut state.sync_collections.history;
    history.insert(0, record);
    history.truncate(SYNC_HISTORY_LIMIT);
}

/// 集合单元测试共用:脚本化 daemon、DTO 构造与对账状态。
#[cfg(test)]
mod test_support {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;

    use fluxdown_protocol::version::preferred_market_entry;
    use fluxdown_protocol::{
        ApplicationErrorCode, ErrorReason, MarketEntryDto, RpcErrorData, SYNC_CATALOG_GENERATION,
        SyncCollectionPolicyDto, method,
    };
    use serde_json::{Value, json};

    use super::{Ctx, DaemonRpc};
    use crate::state::{AgentState, PersistedSyncEntry};

    /// 测试里的本机版本:固定成发布版号,本地构建的 `APP_VERSION` 对门槛从宽放行。
    pub(super) const HOST_VERSION: &str = "1.0.0";

    /// 记录调用、按方法返回脚本化响应的 daemon。市场安装与真实 daemon 一致:只装最新可装版本,
    /// 请求里钉的 `version` 与之不同就以 `Conflict` 拒绝。
    #[derive(Default)]
    pub(super) struct ScriptedDaemon {
        calls: Mutex<Vec<(String, Value)>>,
        pub(super) plugins: Mutex<Vec<Value>>,
        pub(super) market: Mutex<Vec<Value>>,
        pub(super) sources: Mutex<Vec<Value>>,
        /// `daemon.config.get` 的 `(revision, values)`。
        pub(super) config: Mutex<(u64, BTreeMap<String, String>)>,
    }

    impl ScriptedDaemon {
        /// 某方法的全部调用参数(按调用顺序)。
        pub(super) fn called(&self, method: &str) -> Vec<Value> {
            self.calls
                .lock()
                .expect("calls lock")
                .iter()
                .filter(|(name, _)| name == method)
                .map(|(_, params)| params.clone())
                .collect()
        }

        pub(super) fn plugin_version(&self, identity: &str) -> Option<String> {
            self.plugins
                .lock()
                .expect("plugins lock")
                .iter()
                .find(|plugin| plugin["identity"] == identity)
                .and_then(|plugin| plugin["version"].as_str().map(str::to_owned))
        }

        fn market_install(&self, params: &Value) -> Result<Value, RpcErrorData> {
            let identity = params["pluginId"].as_str().unwrap_or_default();
            // 与引擎 `install_latest` 同规则:本版本可装的最新条目。
            let entries: Vec<MarketEntryDto> = serde_json::from_value(Value::Array(
                self.market.lock().expect("market lock").clone(),
            ))
            .expect("market entries");
            let latest =
                preferred_market_entry(&entries, identity, HOST_VERSION).ok_or_else(|| {
                    RpcErrorData::new(ApplicationErrorCode::NotFound, false)
                        .with_reason(ErrorReason::PluginNotInMarket)
                })?;
            let version = latest.version.as_str();
            if params["version"]
                .as_str()
                .is_some_and(|pinned| pinned != version)
            {
                return Err(RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(ErrorReason::MarketVersionChanged));
            }
            let mut plugins = self.plugins.lock().expect("plugins lock");
            plugins.retain(|plugin| plugin["identity"] != identity);
            plugins.push(plugin_json(identity, "market", version));
            Ok(json!({ "ok": true }))
        }
    }

    #[async_trait::async_trait]
    impl DaemonRpc for ScriptedDaemon {
        async fn rpc(&self, method: &str, params: Option<Value>) -> Result<Value, RpcErrorData> {
            let params = params.unwrap_or(Value::Null);
            self.calls
                .lock()
                .expect("calls lock")
                .push((method.to_owned(), params.clone()));
            match method {
                method::DAEMON_PLUGIN_LIST => Ok(Value::Array(
                    self.plugins.lock().expect("plugins lock").clone(),
                )),
                method::DAEMON_PLUGIN_REMOVALS => Ok(json!({ "removals": {} })),
                method::DAEMON_PLUGIN_MARKET_LIST => Ok(Value::Array(
                    self.market.lock().expect("market lock").clone(),
                )),
                method::DAEMON_PLUGIN_MARKET_INSTALL => self.market_install(&params),
                method::DAEMON_PLUGIN_UNINSTALL => {
                    self.plugins
                        .lock()
                        .expect("plugins lock")
                        .retain(|plugin| plugin["identity"] != params["identity"]);
                    Ok(json!({ "ok": true }))
                }
                method::DAEMON_PLUGIN_UPDATE_SETTINGS => Ok(json!({ "ok": true, "rejected": [] })),
                method::DAEMON_RSS_LIST_SOURCES => Ok(Value::Array(
                    self.sources.lock().expect("sources lock").clone(),
                )),
                method::DAEMON_CONFIG_GET => {
                    let (revision, values) = self.config.lock().expect("config lock").clone();
                    Ok(json!({ "revision": revision, "values": values }))
                }
                _ => Ok(json!({ "ok": true })),
            }
        }
    }

    pub(super) fn ctx<'a>(daemon: &'a ScriptedDaemon, url_safe: &'a BTreeSet<String>) -> Ctx<'a> {
        Ctx {
            daemon,
            policy: SyncCollectionPolicyDto::default(),
            url_safe,
            app_version: HOST_VERSION,
            private: None,
        }
    }

    /// 已加载、已启用的插件(`daemon.plugin.list` 的一项)。
    pub(super) fn plugin_json(identity: &str, origin: &str, version: &str) -> Value {
        json!({
            "identity": identity, "name": identity, "version": version, "enabled": true,
            "origin": origin, "devMode": origin == "dev", "disabledReason": "None",
            "settings": [], "settingsValues": {}
        })
    }

    /// 插件配置项声明;`sync` 为 manifest 的 `sync` 标记。
    pub(super) fn setting_field(key: &str, widget: &str, sync: bool) -> Value {
        json!({ "key": key, "title": key, "type": "string", "widget": widget, "sync": sync })
    }

    pub(super) fn market_json(identity: &str, version: &str, sequence: u64, yanked: &str) -> Value {
        json!({
            "pluginId": identity, "version": version, "sequence": sequence, "contentHash": "h",
            "minAppVersion": "", "yanked": yanked
        })
    }

    /// 已确认当前同步目录代次的状态(集合默认同步)。
    pub(super) fn synced_state() -> AgentState {
        AgentState {
            sync_ack_generation: SYNC_CATALOG_GENERATION,
            ..AgentState::default()
        }
    }

    /// 云端基线里的一条存活记录(由另一台设备写入)。
    pub(super) fn cloud_entry(value: Value, version: u64) -> PersistedSyncEntry {
        PersistedSyncEntry {
            value,
            version,
            dirty: false,
            deleted: false,
            edited_at_ms: Some(1),
            last_device: Some("device-2".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::sync_collections::{RSS_SOURCES_SCOPE, member_key};
    use serde_json::json;

    use super::test_support::{cloud_entry, synced_state};
    use super::*;

    fn rss_obs() -> Observation {
        Observation {
            providers: BTreeSet::from(["rss".to_owned()]),
            ..Observation::default()
        }
    }

    fn plan_rss(state: &mut AgentState, incoming: SyncIncoming) -> Plan {
        let obs = rss_obs();
        let input = PlanInput {
            scope: RSS_SOURCES_SCOPE,
            col: &rss::Rss,
            obs: &obs,
            policy: SyncCollectionPolicyDto {
                incoming,
                ..SyncCollectionPolicyDto::default()
            },
            edited_at: 1,
            mode: Mode::Normal,
        };
        plan_scope(state, &input)
    }

    fn drafts(state: &AgentState) -> Vec<&PendingRecord> {
        state
            .sync_collections
            .pending
            .iter()
            .filter(|item| item.kind == SyncPendingKind::Credentials)
            .collect()
    }

    #[test]
    fn needs_is_written_even_when_empty_and_sorted_otherwise() {
        let mut shared = Map::new();
        set_needs(&mut shared, BTreeSet::new());
        assert_eq!(shared["needs"], json!([]));
        set_needs(&mut shared, BTreeSet::from(["url", "cookies"]));
        assert_eq!(shared["needs"], json!(["cookies", "url"]));
    }

    #[test]
    fn a_pending_credentials_draft_follows_the_cloud_member() {
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let mut state = synced_state();
        state.sync_entries.insert(
            key.clone(),
            cloud_entry(
                json!({"v":1,"source_id":"s1","name":"Old","interval_minutes":30,"needs":["url"]}),
                2,
            ),
        );
        let plan = plan_rss(&mut state, SyncIncoming::Auto);
        assert!(plan.ops.is_empty());
        let created = drafts(&state);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].label, "Old");
        assert_eq!(created[0].missing_fields, ["url"]);

        // 另一台设备改了名字、间隔,并给订阅加了 cookies。
        state.sync_entries.insert(
            key.clone(),
            cloud_entry(
                json!({
                    "v":1,"source_id":"s1","name":"New","interval_minutes":60,
                    "needs":["url","cookies"]
                }),
                3,
            ),
        );
        let plan = plan_rss(&mut state, SyncIncoming::Auto);
        assert!(plan.ops.is_empty());
        let refreshed = drafts(&state);
        assert_eq!(refreshed.len(), 1, "the draft is replaced, not duplicated");
        let draft = refreshed[0];
        assert_eq!(draft.label, "New");
        assert_eq!(draft.missing_fields, ["url", "cookies"]);
        assert_eq!(draft.fields["name"], json!("New"));
        assert_eq!(draft.fields["interval_minutes"], json!(60));
        assert!(draft.fields.get("needs").is_none());
        assert_eq!(draft.wire["name"], json!("New"));
        assert_eq!(draft.wire["needs"], json!(["url", "cookies"]));
    }

    #[test]
    fn a_pending_draft_is_not_asked_about_again_under_the_ask_policy() {
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let mut state = synced_state();
        state.sync_entries.insert(
            key.clone(),
            cloud_entry(
                json!({"v":1,"source_id":"s1","name":"Feed","needs":["url"]}),
                2,
            ),
        );
        plan_rss(&mut state, SyncIncoming::Auto);
        assert_eq!(drafts(&state).len(), 1);
        // 重启后 `accepted` 已丢失,但草稿还在:不能退回「新成员先询问」。
        state.sync_runtime.accepted.clear();
        plan_rss(&mut state, SyncIncoming::Ask);
        assert_eq!(drafts(&state).len(), 1);
        assert!(
            pending_for(&state, SyncPendingKind::Incoming, &key).is_none(),
            "no second approval prompt"
        );
    }

    #[test]
    fn a_draft_is_dropped_and_the_member_created_when_the_cloud_no_longer_needs_credentials() {
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let mut state = synced_state();
        state.sync_entries.insert(
            key.clone(),
            cloud_entry(
                json!({"v":1,"source_id":"s1","name":"Feed","needs":["url"]}),
                2,
            ),
        );
        plan_rss(&mut state, SyncIncoming::Auto);
        assert_eq!(drafts(&state).len(), 1);

        state.sync_entries.insert(
            key.clone(),
            cloud_entry(
                json!({
                    "v":1,"source_id":"s1","name":"Feed","url":"https://example.com/feed.xml",
                    "needs":[]
                }),
                3,
            ),
        );
        let plan = plan_rss(&mut state, SyncIncoming::Auto);
        assert!(drafts(&state).is_empty());
        assert!(matches!(
            plan.ops.as_slice(),
            [Op::Upsert {
                existing: false,
                ..
            }]
        ));
    }
}
