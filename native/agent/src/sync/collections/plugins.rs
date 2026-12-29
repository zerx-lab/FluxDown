//! 插件集合(设计 §2.5 / §4):`plugins.installed`(安装 + 启用)与 `plugins.settings`(配置)。
//!
//! 同步值只有 `identity + origin + version (+ enabled)`;包只从公开市场索引或 FluxCloud 私有目录解析,
//! 信任锚是它们而不是同步值。授权(consent)从不跨设备继承:安装后仍有待授权项则保持禁用。
//! 本地包 / 开发模式不同步;版本只升不降;远端卸载只给 `plugins.installed` 留墓碑,配置留在云端。

use std::collections::BTreeSet;

use async_trait::async_trait;
use fluxdown_protocol::daemon::{PluginRemovalsDto, PluginSettingsUpdateResultDto};
use fluxdown_protocol::method;
use fluxdown_protocol::sync_collections::{PLUGIN_SETTINGS_SCOPE, PLUGINS_SCOPE};
use fluxdown_protocol::version::{preferred_market_entry, supports_min_app_version};
use fluxdown_protocol::{
    ApplicationErrorCode, ErrorReason, MarketEntryDto, MarketInstallRequest, PluginDto,
    PrivatePluginInstallRequest, RpcErrorData,
};
use serde_json::{Map, Value, json};

use super::{
    Collection, CollectionError, Ctx, LocalMember, MemberStatus, NewMember, Observation, Op,
    Outcome, PrivateInstaller, WIRE_VERSION, failed, is_unsupported, observe_error, rpc_typed,
    text,
};
use crate::private_plugin::PrivatePluginService;
use crate::update::is_newer;

pub(in crate::sync) struct Plugins;
pub(in crate::sync) struct PluginSettings;

/// 配置里不上云的控件(凭据 / 本机路径)。
const DEVICE_WIDGETS: [&str; 2] = ["password", "folder"];

/// 本机插件按云同步的归类。
enum Class {
    Syncable,
    Unsyncable(&'static str),
    /// 暂时无法判定(加载失败 / 市场索引读不到):不推送、不应用、不产生墓碑。
    Unobservable,
}

/// 一次观察的插件清单 + 市场索引(仅当有来源不明的旧版安装时才读)。
struct Inventory {
    plugins: Vec<PluginDto>,
    market: Option<Vec<MarketEntryDto>>,
}

/// 来源归一:旧 daemon 不下发 `origin` 时按 `source` / `dev_mode` 推断。
fn origin_of(plugin: &PluginDto) -> &str {
    match plugin.origin.as_str() {
        "" if plugin.dev_mode => "dev",
        "" if plugin.source == "private" => "private",
        "" => "legacy",
        other => other,
    }
}

impl Inventory {
    fn classify(&self, plugin: &PluginDto) -> Class {
        let origin = origin_of(plugin);
        if plugin.dev_mode || origin == "dev" {
            return Class::Unsyncable("devMode");
        }
        match origin {
            "local" => return Class::Unsyncable("localPackage"),
            "market" | "private" => {}
            _ => match &self.market {
                Some(entries) => {
                    if !entries
                        .iter()
                        .any(|entry| entry.plugin_id == plugin.identity)
                    {
                        return Class::Unsyncable("localPackage");
                    }
                }
                None => return Class::Unobservable,
            },
        }
        if plugin.load_status == "Failed" {
            return Class::Unobservable;
        }
        Class::Syncable
    }

    /// 线上 `origin`:旧版安装在市场索引里有同 identity 时按 `market` 处理。
    fn wire_origin(plugin: &PluginDto) -> &'static str {
        if origin_of(plugin) == "private" {
            "private"
        } else {
            "market"
        }
    }
}

async fn read_inventory(ctx: &Ctx<'_>) -> Result<Inventory, CollectionError> {
    let plugins: Vec<PluginDto> = rpc_typed(ctx.daemon, method::DAEMON_PLUGIN_LIST, None)
        .await
        .map_err(|error| observe_error("listing plugins", &error))?;
    let needs_index = plugins
        .iter()
        .any(|plugin| origin_of(plugin) == "legacy" && !plugin.dev_mode);
    let market = if needs_index {
        match rpc_typed::<Vec<MarketEntryDto>>(ctx.daemon, method::DAEMON_PLUGIN_MARKET_LIST, None)
            .await
        {
            Ok(entries) => Some(entries),
            Err(error) => {
                tracing::debug!(code = ?error.code, "plugin market index unavailable for sync classification");
                None
            }
        }
    } else {
        None
    };
    Ok(Inventory { plugins, market })
}

async fn list_plugins(ctx: &Ctx<'_>) -> Result<Vec<PluginDto>, RpcErrorData> {
    rpc_typed(ctx.daemon, method::DAEMON_PLUGIN_LIST, None).await
}

fn has_pending_consent(plugin: &PluginDto) -> bool {
    !plugin.consent_pending.is_empty() || !plugin.consent_pending_hosts.is_empty()
}

/// 配置项是否上云:`password` / `folder` 控件与 manifest 标 `sync: false` 的不上云。
fn setting_syncs(plugin: &PluginDto, key: &str) -> bool {
    plugin
        .settings
        .iter()
        .find(|field| field.key == key)
        .is_some_and(|field| field.sync && !DEVICE_WIDGETS.contains(&field.widget.as_str()))
}

/// 凭据类配置项:不上云、且不是本机路径(`folder`)的项(`password` 控件、manifest 标 `sync: false` 或
/// 宿主按凭据词判定的项)。本机开启「同时同步凭据」时随配置上云。
fn setting_is_secret(plugin: &PluginDto, key: &str) -> bool {
    plugin
        .settings
        .iter()
        .find(|field| field.key == key)
        .is_some_and(|field| !setting_syncs(plugin, key) && field.widget != "folder")
}

/// 线上值里随配置共享的凭据类配置项键(`secret_keys`)。
fn wire_secret_keys(wire: &Map<String, Value>) -> BTreeSet<&str> {
    wire.get("secret_keys")
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn plugin_label(plugin: &PluginDto) -> String {
    if plugin.name.is_empty() {
        plugin.identity.clone()
    } else {
        plugin.name.clone()
    }
}

fn plugin_wire(plugin: &PluginDto) -> Map<String, Value> {
    let mut shared = Map::new();
    shared.insert("v".to_owned(), Value::from(WIRE_VERSION));
    shared.insert("identity".to_owned(), Value::from(plugin.identity.as_str()));
    shared.insert(
        "origin".to_owned(),
        Value::from(Inventory::wire_origin(plugin)),
    );
    shared.insert("version".to_owned(), Value::from(plugin.version.as_str()));
    // 只有用户手动关闭才算「关」;熔断 / 撤销 / 待授权都是设备状态,不进投影(取 base)。
    if !has_pending_consent(plugin) {
        if plugin.enabled {
            shared.insert("enabled".to_owned(), Value::Bool(true));
        } else if plugin.disabled_reason == "Manual" {
            shared.insert("enabled".to_owned(), Value::Bool(false));
        }
    }
    shared
}

#[async_trait]
impl Collection for Plugins {
    fn scope(&self) -> &'static str {
        PLUGINS_SCOPE
    }

    fn member_id(&self, wire: &Map<String, Value>) -> Option<String> {
        Some(text(wire, "identity").to_owned()).filter(|id| !id.is_empty())
    }

    fn wire_label(&self, wire: &Map<String, Value>) -> String {
        text(wire, "identity").to_owned()
    }

    async fn observe(&self, ctx: &Ctx<'_>) -> Result<Observation, CollectionError> {
        let inventory = read_inventory(ctx).await?;
        // 删除事实:没有记录的缺席是「本机缺失」(按云端恢复),不是用户卸载。
        let removals: PluginRemovalsDto =
            rpc_typed(ctx.daemon, method::DAEMON_PLUGIN_REMOVALS, None)
                .await
                .map_err(|error| observe_error("reading plugin removals", &error))?;
        let members = inventory
            .plugins
            .iter()
            .map(|plugin| {
                let (status, shared) = match inventory.classify(plugin) {
                    Class::Syncable => (MemberStatus::Syncable, plugin_wire(plugin)),
                    Class::Unsyncable(reason) => (MemberStatus::Unsyncable(reason), Map::new()),
                    Class::Unobservable => (MemberStatus::Unobservable, Map::new()),
                };
                LocalMember {
                    id: plugin.identity.clone(),
                    label: plugin_label(plugin),
                    shared,
                    status,
                    has_local_fields: false,
                    consent_pending: has_pending_consent(plugin),
                }
            })
            .collect();
        Ok(Observation {
            members,
            explicit_removals: Some(removals.removals.into_keys().collect()),
            providers: BTreeSet::new(),
            installed: BTreeSet::new(),
        })
    }

    fn classify_new(&self, wire: &Map<String, Value>, _obs: &Observation) -> NewMember {
        match text(wire, "origin") {
            "market" | "private" => NewMember::Ready,
            // 云端值带了不可同步的来源:当毒值跳过。
            _ => NewMember::Skip,
        }
    }

    async fn apply(&self, ctx: &Ctx<'_>, op: &Op) -> Outcome {
        match op {
            Op::Upsert { id, wire, .. } => upsert(ctx, id, wire).await,
            Op::Remove { id, .. } => uninstall(ctx, id).await,
        }
    }
}

/// 按云端记录安装 / 升级 / 启停一个插件。
async fn upsert(ctx: &Ctx<'_>, identity: &str, wire: &Map<String, Value>) -> Outcome {
    let origin = text(wire, "origin");
    let wire_version = text(wire, "version");
    if !matches!(origin, "market" | "private") || wire_version.is_empty() {
        return Outcome::Deferred;
    }
    let plugins = match list_plugins(ctx).await {
        Ok(plugins) => plugins,
        Err(error) => return plugin_failure("listing plugins", &error),
    };
    let local = plugins.iter().find(|plugin| plugin.identity == identity);
    if let Some(local) = local {
        let class_local = origin_of(local);
        if local.dev_mode || matches!(class_local, "dev" | "local") || local.load_status == "Failed"
        {
            return Outcome::Deferred;
        }
    }
    let mut changed = false;
    let wants_install = match local {
        None => true,
        Some(local) => is_newer(wire_version, &local.version).unwrap_or_else(|error| {
            tracing::debug!(%error, "comparing plugin versions failed; keeping the installed one");
            false
        }),
    };
    if wants_install {
        match install(ctx, origin, identity, local.map(|p| p.version.as_str())).await {
            Ok(installed) => changed |= installed,
            Err(outcome) => return outcome,
        }
    }
    let Some(plugin) = (if changed {
        match list_plugins(ctx).await {
            Ok(plugins) => plugins
                .into_iter()
                .find(|plugin| plugin.identity == identity),
            Err(error) => return plugin_failure("listing plugins", &error),
        }
    } else {
        plugins
            .into_iter()
            .find(|plugin| plugin.identity == identity)
    }) else {
        return if changed {
            Outcome::Failed("plugin missing after install".to_owned())
        } else {
            Outcome::Deferred
        };
    };

    if has_pending_consent(&plugin) {
        // 授权从不跨设备继承:保持禁用,等本机用户确认。
        if plugin.enabled && set_enabled(ctx, identity, false).await.is_err() {
            return Outcome::Failed("disabling a plugin that awaits consent failed".to_owned());
        }
        return Outcome::ConsentPending;
    }
    let wanted = wire.get("enabled").and_then(Value::as_bool);
    let toggle = match wanted {
        Some(true) => {
            !plugin.enabled && matches!(plugin.disabled_reason.as_str(), "" | "None" | "Manual")
        }
        Some(false) => plugin.enabled,
        None => false,
    };
    if toggle {
        if let Err(outcome) = set_enabled(ctx, identity, wanted == Some(true)).await {
            return outcome;
        }
        changed = true;
    }
    Outcome::Applied { changed }
}

async fn set_enabled(ctx: &Ctx<'_>, identity: &str, enabled: bool) -> Result<(), Outcome> {
    ctx.daemon
        .rpc(
            method::DAEMON_PLUGIN_SET_ENABLED,
            Some(json!({ "identity": identity, "enabled": enabled })),
        )
        .await
        .map(|_| ())
        .map_err(|error| plugin_failure("toggling a plugin", &error))
}

/// 从市场 / 私有目录安装(或升级到)本版本可装的最新版本。`Ok(true)` = 实际安装了。
///
/// daemon 的市场安装与私有目录只装本版本可装的最新版本,不能钉住云端记录的版本;云端版本只用来判断
/// 本机是否落后(见 `upsert`)。永不降级:可装版本不比本机新就不动。
async fn install(
    ctx: &Ctx<'_>,
    origin: &str,
    identity: &str,
    local_version: Option<&str>,
) -> Result<bool, Outcome> {
    let (entry, via_private) = if origin == "private" {
        let Some(private) = ctx.private else {
            return Err(Outcome::Deferred);
        };
        let entry = private
            .installable_entry(identity)
            .await
            .map_err(|error| plugin_failure("reading the private catalog", &error))?
            .ok_or(Outcome::Unsupported("pluginUnavailable"))?;
        (entry, true)
    } else {
        let entries: Vec<MarketEntryDto> =
            rpc_typed(ctx.daemon, method::DAEMON_PLUGIN_MARKET_LIST, None)
                .await
                .map_err(|error| plugin_failure("reading the plugin market", &error))?;
        let entry = preferred_market_entry(&entries, identity, ctx.app_version)
            .cloned()
            .ok_or(Outcome::Unsupported("pluginUnavailable"))?;
        (entry, false)
    };
    // 永不降级:目标版本不比本机新就不动。
    if let Some(local) = local_version
        && !is_newer(&entry.version, local).unwrap_or(false)
    {
        return Ok(false);
    }
    // 选版已优先可装版本:到这里仍不满足说明一个都装不上。
    if !supports_min_app_version(ctx.app_version, &entry.min_app_version) {
        return Err(Outcome::Unsupported("needsAppUpdate"));
    }
    if via_private {
        let Some(private) = ctx.private else {
            return Err(Outcome::Deferred);
        };
        private
            .install_entry(identity, &entry.version)
            .await
            .map_err(|error| plugin_failure("installing a private plugin", &error))?;
    } else {
        let params = serde_json::to_value(MarketInstallRequest {
            plugin_id: identity.to_owned(),
            version: Some(entry.version.clone()),
        })
        .map_err(|error| Outcome::Failed(format!("encoding a market install request: {error}")))?;
        ctx.daemon
            .rpc(method::DAEMON_PLUGIN_MARKET_INSTALL, Some(params))
            .await
            .map_err(|error| plugin_failure("installing a market plugin", &error))?;
    }
    Ok(true)
}

async fn uninstall(ctx: &Ctx<'_>, identity: &str) -> Outcome {
    let plugins = match list_plugins(ctx).await {
        Ok(plugins) => plugins,
        Err(error) => return plugin_failure("listing plugins", &error),
    };
    let Some(local) = plugins.iter().find(|plugin| plugin.identity == identity) else {
        return Outcome::Applied { changed: false };
    };
    if local.dev_mode || matches!(origin_of(local), "dev" | "local") {
        return Outcome::Deferred;
    }
    match ctx
        .daemon
        .rpc(
            method::DAEMON_PLUGIN_UNINSTALL,
            Some(json!({ "identity": identity })),
        )
        .await
    {
        Ok(_) => Outcome::Applied { changed: true },
        Err(error) => plugin_failure("uninstalling a plugin", &error),
    }
}

/// daemon / 市场 / 私有目录失败映射为结果:缺功能 → 不支持;未登录 → 推迟;确定性拒绝 → 不可用;其余重试。
fn plugin_failure(what: &str, error: &RpcErrorData) -> Outcome {
    if is_unsupported(error) {
        return Outcome::Unsupported("featureMissing");
    }
    if error.code == ApplicationErrorCode::Unauthorized {
        return Outcome::Deferred;
    }
    match error.reason {
        Some(
            ErrorReason::PluginNotInMarket
            | ErrorReason::PluginYanked
            | ErrorReason::PluginPackageInvalid
            | ErrorReason::PluginPackageTooLarge,
        ) => Outcome::Unsupported("pluginUnavailable"),
        _ => failed(what, error),
    }
}

#[async_trait]
impl PrivateInstaller for PrivatePluginService {
    async fn installable_entry(
        &self,
        identity: &str,
    ) -> Result<Option<MarketEntryDto>, RpcErrorData> {
        let listing = self.list().await?;
        if !listing.signed_in {
            return Err(RpcErrorData::new(ApplicationErrorCode::Unauthorized, false));
        }
        Ok(preferred_market_entry(&listing.entries, identity, self.app_version).cloned())
    }

    async fn install_entry(&self, identity: &str, version: &str) -> Result<(), RpcErrorData> {
        self.install(PrivatePluginInstallRequest {
            plugin_id: identity.to_owned(),
            version: version.to_owned(),
        })
        .await
        .map(|_| ())
    }
}

// ---- 插件配置 ----

/// 一个插件上云的配置值(只含已显式保存、且允许上云的键)与其中的凭据类键。`share_credentials` 时
/// 凭据类配置项也上云(空值同样上传:本机清空后云端旧值随之清空,接收方遇到空值保留自己的)。
fn synced_values(plugin: &PluginDto, share_credentials: bool) -> (Map<String, Value>, Vec<String>) {
    let mut values = Map::new();
    let mut secrets = Vec::new();
    for (key, value) in &plugin.settings_values {
        if setting_syncs(plugin, key) {
            values.insert(key.clone(), Value::from(value.as_str()));
        } else if share_credentials && setting_is_secret(plugin, key) {
            values.insert(key.clone(), Value::from(value.as_str()));
            secrets.push(key.clone());
        }
    }
    secrets.sort();
    (values, secrets)
}

#[async_trait]
impl Collection for PluginSettings {
    fn scope(&self) -> &'static str {
        PLUGIN_SETTINGS_SCOPE
    }

    fn member_id(&self, wire: &Map<String, Value>) -> Option<String> {
        Some(text(wire, "identity").to_owned()).filter(|id| !id.is_empty())
    }

    fn wire_label(&self, wire: &Map<String, Value>) -> String {
        text(wire, "identity").to_owned()
    }

    async fn observe(&self, ctx: &Ctx<'_>) -> Result<Observation, CollectionError> {
        let inventory = read_inventory(ctx).await?;
        let mut members = Vec::new();
        let mut installed = BTreeSet::new();
        for plugin in &inventory.plugins {
            let (status, shared) = match inventory.classify(plugin) {
                Class::Syncable => {
                    installed.insert(plugin.identity.clone());
                    let (values, secrets) = synced_values(plugin, ctx.policy.sync_credentials);
                    if values.is_empty() {
                        continue;
                    }
                    let mut shared = Map::new();
                    shared.insert("v".to_owned(), Value::from(WIRE_VERSION));
                    shared.insert("identity".to_owned(), Value::from(plugin.identity.as_str()));
                    shared.insert("values".to_owned(), Value::Object(values));
                    if !secrets.is_empty() {
                        shared.insert(
                            "secret_keys".to_owned(),
                            Value::Array(secrets.into_iter().map(Value::from).collect()),
                        );
                    }
                    (MemberStatus::Syncable, shared)
                }
                // 不可同步的插件只在有配置项时显示一行,让引擎保留它的影子、不应用云端值。
                Class::Unsyncable(reason) => {
                    if plugin.settings.is_empty() && plugin.settings_values.is_empty() {
                        continue;
                    }
                    (MemberStatus::Unsyncable(reason), Map::new())
                }
                // 加载失败 / 来源暂不可判:缺席不能当成「本机缺失」,否则每轮都会用云端值覆盖它。
                Class::Unobservable => (MemberStatus::Unobservable, Map::new()),
            };
            members.push(LocalMember {
                id: plugin.identity.clone(),
                label: plugin_label(plugin),
                shared,
                status,
                has_local_fields: false,
                consent_pending: false,
            });
        }
        Ok(Observation {
            members,
            // 卸载插件不删云端配置:本机缺席的配置成员一律算「本机缺失」。
            explicit_removals: Some(BTreeSet::new()),
            providers: BTreeSet::new(),
            installed,
        })
    }

    fn classify_new(&self, wire: &Map<String, Value>, obs: &Observation) -> NewMember {
        if obs.installed.contains(text(wire, "identity")) {
            NewMember::Ready
        } else {
            // 本机没装这个插件:配置留在云端,装上以后再应用。
            NewMember::Skip
        }
    }

    fn new_member_needs_approval(&self) -> bool {
        false
    }

    async fn apply(&self, ctx: &Ctx<'_>, op: &Op) -> Outcome {
        match op {
            // 远端清除配置不动本机已有配置。
            Op::Remove { .. } => Outcome::Deferred,
            Op::Upsert { id, wire, .. } => apply_settings(ctx, id, wire).await,
        }
    }

    fn remove_credentials(&self, wire: &mut Map<String, Value>, _url_safe: bool) -> bool {
        let Some(Value::Array(keys)) = wire.remove("secret_keys") else {
            return false;
        };
        if let Some(values) = wire.get_mut("values").and_then(Value::as_object_mut) {
            for key in keys.iter().filter_map(Value::as_str) {
                values.remove(key);
            }
        }
        true
    }
}

async fn apply_settings(ctx: &Ctx<'_>, identity: &str, wire: &Map<String, Value>) -> Outcome {
    let plugins = match list_plugins(ctx).await {
        Ok(plugins) => plugins,
        Err(error) => return plugin_failure("listing plugins", &error),
    };
    let Some(plugin) = plugins.iter().find(|plugin| plugin.identity == identity) else {
        return Outcome::Deferred;
    };
    if plugin.dev_mode
        || matches!(origin_of(plugin), "dev" | "local")
        || plugin.load_status == "Failed"
    {
        return Outcome::Deferred;
    }
    let Some(values) = wire.get("values").and_then(Value::as_object) else {
        return Outcome::Deferred;
    };
    // 云端值只写本机 schema 认识、且允许上云的键,以及别的设备随配置共享的非空凭据类键;并且只写与
    // 本机不同的。
    let secrets = wire_secret_keys(wire);
    let entries: Map<String, Value> = values
        .iter()
        .filter_map(|(key, value)| Some((key, value.as_str()?)))
        .filter(|(key, value)| {
            setting_syncs(plugin, key)
                || (!value.is_empty()
                    && secrets.contains(key.as_str())
                    && setting_is_secret(plugin, key))
        })
        .filter(|(key, value)| {
            plugin.settings_values.get(key.as_str()).map(String::as_str) != Some(*value)
        })
        .map(|(key, value)| (key.clone(), Value::from(value)))
        .collect();
    if entries.is_empty() {
        return Outcome::Applied { changed: false };
    }
    let written: Vec<String> = entries.keys().cloned().collect();
    let params = json!({ "identity": identity, "entries": entries, "lenient": true });
    match rpc_typed::<PluginSettingsUpdateResultDto>(
        ctx.daemon,
        method::DAEMON_PLUGIN_UPDATE_SETTINGS,
        Some(params),
    )
    .await
    {
        Ok(result) => {
            if !result.rejected.is_empty() {
                let keys: Vec<&str> = result
                    .rejected
                    .iter()
                    .map(|item| item.key.as_str())
                    .collect();
                tracing::debug!(
                    identity,
                    ?keys,
                    "plugin setting values were rejected by the schema"
                );
            }
            Outcome::Applied {
                changed: result.rejected.len() < written.len(),
            }
        }
        // 旧 daemon 不认 `lenient` 且某值不合本机 schema:整包被拒。按「已处理」收敛,不无限重试。
        Err(error) if error.code == ApplicationErrorCode::InvalidArgument => {
            tracing::debug!(
                identity,
                "plugin settings rejected as a whole by the daemon"
            );
            Outcome::Applied { changed: false }
        }
        Err(error) => plugin_failure("updating plugin settings", &error),
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::SyncCollectionPolicyDto;
    use fluxdown_protocol::sync_collections::member_key;

    use super::super::test_support::{
        ScriptedDaemon, cloud_entry, ctx, market_json, plugin_json, setting_field, synced_state,
    };
    use super::super::{Mode, PlanInput, ScopeSummary, finish_scope, plan_scope};
    use super::*;
    use crate::state::{AgentState, PersistedSyncEntry, SyncMemberRecord};

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn wire(identity: &str, version: &str) -> Map<String, Value> {
        object(json!({ "v": 1, "identity": identity, "origin": "market", "version": version }))
    }

    fn daemon_with(plugins: Vec<Value>, market: Vec<Value>) -> ScriptedDaemon {
        let daemon = ScriptedDaemon::default();
        *daemon.plugins.lock().expect("plugins lock") = plugins;
        *daemon.market.lock().expect("market lock") = market;
        daemon
    }

    /// 带一个可同步配置项 `quality` 的插件。
    fn plugin_with_settings(identity: &str, origin: &str) -> Value {
        let mut plugin = plugin_json(identity, origin, "1.0.0");
        plugin["settings"] = json!([setting_field("quality", "text", true)]);
        plugin["settingsValues"] = json!({ "quality": "1080p" });
        plugin
    }

    fn installs(daemon: &ScriptedDaemon) -> Vec<Value> {
        daemon.called(method::DAEMON_PLUGIN_MARKET_INSTALL)
    }

    fn plan_input<'a>(
        scope: &'static str,
        col: &'a dyn Collection,
        obs: &'a Observation,
    ) -> PlanInput<'a> {
        PlanInput {
            scope,
            col,
            obs,
            policy: SyncCollectionPolicyDto::default(),
            edited_at: 1,
            mode: Mode::Normal,
        }
    }

    async fn apply_all(cx: &Ctx<'_>, col: &dyn Collection, ops: &[Op]) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        for op in ops {
            outcomes.push(col.apply(cx, op).await);
        }
        outcomes
    }

    /// 云端有墓碑的安装记录 + 存活的配置记录,本机都有对账影子。
    fn tombstoned_install_with_live_settings(state: &mut AgentState) -> (String, String) {
        let install_key = member_key(PLUGINS_SCOPE, "a@b");
        let settings_key = member_key(PLUGIN_SETTINGS_SCOPE, "a@b");
        let installed = json!({ "v": 1, "identity": "a@b", "origin": "market", "version": "1.0.0", "enabled": true });
        let settings = json!({ "v": 1, "identity": "a@b", "values": { "quality": "1080p" } });
        state.sync_entries.insert(
            install_key.clone(),
            PersistedSyncEntry {
                value: Value::Null,
                version: 3,
                dirty: false,
                deleted: true,
                edited_at_ms: Some(1),
                last_device: Some("device-2".to_owned()),
            },
        );
        state
            .sync_entries
            .insert(settings_key.clone(), cloud_entry(settings.clone(), 2));
        for (key, shadow) in [(&install_key, installed), (&settings_key, settings)] {
            state.sync_collections.members.insert(
                key.clone(),
                SyncMemberRecord {
                    shadow,
                    adopt_next: false,
                    applied_version: 2,
                },
            );
        }
        (install_key, settings_key)
    }

    // ---- 市场安装 ----

    /// 1.0.0 可装,2.0.0 要求更高的 App 版本。
    fn market_with_newer_app_requirement() -> Vec<Value> {
        let mut latest = market_json("a@b", "2.0.0", 2, "none");
        latest["minAppVersion"] = json!("999.0.0");
        vec![market_json("a@b", "1.0.0", 1, "none"), latest]
    }

    #[tokio::test]
    async fn an_incompatible_latest_version_is_skipped_for_the_newest_installable_one() {
        let daemon = daemon_with(Vec::new(), market_with_newer_app_requirement());
        let url_safe = BTreeSet::new();
        let outcome = upsert(&ctx(&daemon, &url_safe), "a@b", &wire("a@b", "2.0.0")).await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        assert_eq!(
            installs(&daemon),
            vec![json!({ "pluginId": "a@b", "version": "1.0.0" })]
        );
    }

    #[tokio::test]
    async fn an_installed_version_is_kept_when_only_newer_versions_need_an_app_update() {
        let daemon = daemon_with(
            vec![plugin_json("a@b", "market", "1.0.0")],
            market_with_newer_app_requirement(),
        );
        let url_safe = BTreeSet::new();
        let outcome = upsert(&ctx(&daemon, &url_safe), "a@b", &wire("a@b", "2.0.0")).await;
        assert_eq!(outcome, Outcome::Applied { changed: false });
        assert!(installs(&daemon).is_empty());
    }

    #[tokio::test]
    async fn a_new_device_installs_the_latest_version_when_the_cloud_records_an_older_one() {
        let daemon = daemon_with(
            Vec::new(),
            vec![
                market_json("a@b", "1.0.0", 1, "none"),
                market_json("a@b", "2.0.0", 2, "none"),
            ],
        );
        let url_safe = BTreeSet::new();
        let outcome = upsert(&ctx(&daemon, &url_safe), "a@b", &wire("a@b", "1.0.0")).await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        assert_eq!(
            installs(&daemon),
            vec![json!({ "pluginId": "a@b", "version": "2.0.0" })]
        );
        assert_eq!(daemon.plugin_version("a@b").as_deref(), Some("2.0.0"));
    }

    #[tokio::test]
    async fn an_upgrade_to_a_cloud_version_below_the_latest_installs_the_latest() {
        let daemon = daemon_with(
            vec![plugin_json("a@b", "market", "1.0.0")],
            vec![
                market_json("a@b", "1.0.0", 1, "none"),
                market_json("a@b", "1.5.0", 2, "none"),
                market_json("a@b", "2.0.0", 3, "none"),
            ],
        );
        let url_safe = BTreeSet::new();
        let outcome = upsert(&ctx(&daemon, &url_safe), "a@b", &wire("a@b", "1.5.0")).await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        assert_eq!(
            installs(&daemon),
            vec![json!({ "pluginId": "a@b", "version": "2.0.0" })]
        );
    }

    #[tokio::test]
    async fn a_yanked_latest_version_falls_back_to_the_newest_installable_one() {
        let daemon = daemon_with(
            Vec::new(),
            vec![
                market_json("a@b", "1.0.0", 1, "none"),
                market_json("a@b", "2.0.0", 2, "yanked"),
            ],
        );
        let url_safe = BTreeSet::new();
        let outcome = upsert(&ctx(&daemon, &url_safe), "a@b", &wire("a@b", "2.0.0")).await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        assert_eq!(daemon.plugin_version("a@b").as_deref(), Some("1.0.0"));
    }

    #[tokio::test]
    async fn a_plugin_is_never_downgraded() {
        let url_safe = BTreeSet::new();
        // 本机比云端新。
        let daemon = daemon_with(
            vec![plugin_json("a@b", "market", "3.0.0")],
            vec![
                market_json("a@b", "2.0.0", 2, "none"),
                market_json("a@b", "3.0.0", 3, "none"),
            ],
        );
        let outcome = upsert(&ctx(&daemon, &url_safe), "a@b", &wire("a@b", "2.0.0")).await;
        assert_eq!(outcome, Outcome::Applied { changed: false });
        assert!(installs(&daemon).is_empty());

        // 云端比市场最新还新:市场最新不比本机新,同样不动。
        let daemon = daemon_with(
            vec![plugin_json("a@b", "market", "2.0.0")],
            vec![market_json("a@b", "2.0.0", 2, "none")],
        );
        let outcome = upsert(&ctx(&daemon, &url_safe), "a@b", &wire("a@b", "2.5.0")).await;
        assert_eq!(outcome, Outcome::Applied { changed: false });
        assert!(installs(&daemon).is_empty());
        assert_eq!(daemon.plugin_version("a@b").as_deref(), Some("2.0.0"));
    }

    // ---- 配置不带凭据 ----

    fn plugin_with_credential_settings() -> Value {
        let mut plugin = plugin_json("a@b", "market", "1.0.0");
        // daemon 已把 `password` / `folder` 标成不上云;这里故意都标 `sync: true`,验证 agent 自己也不放行。
        plugin["settings"] = json!([
            setting_field("token", "password", true),
            setting_field("download_dir", "folder", true),
            setting_field("private_note", "text", false),
            setting_field("quality", "text", true),
            setting_field("region", "select", true),
        ]);
        plugin["settingsValues"] = json!({
            "token": "hunter2-secret", "download_dir": "/Users/me/dl",
            "private_note": "note-secret", "quality": "1080p", "region": "jp"
        });
        plugin
    }

    #[tokio::test]
    async fn password_folder_and_unsynced_settings_are_never_pushed() {
        let daemon = daemon_with(vec![plugin_with_credential_settings()], Vec::new());
        let url_safe = BTreeSet::new();
        let cx = ctx(&daemon, &url_safe);

        let settings = PluginSettings.observe(&cx).await.expect("observe settings");
        assert_eq!(settings.members.len(), 1);
        assert_eq!(
            settings.members[0].shared["values"],
            json!({ "quality": "1080p", "region": "jp" })
        );
        let pushed = Value::Object(settings.members[0].shared.clone()).to_string();
        for secret in ["hunter2-secret", "/Users/me/dl", "note-secret"] {
            assert!(!pushed.contains(secret), "{secret}");
        }

        // 安装记录只有身份 / 来源 / 版本 / 启用,不带任何配置。
        let installed = Plugins.observe(&cx).await.expect("observe plugins");
        let mut keys: Vec<&str> = installed.members[0]
            .shared
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["enabled", "identity", "origin", "v", "version"]);
    }

    #[tokio::test]
    async fn cloud_values_for_password_folder_unsynced_and_unknown_keys_are_not_applied() {
        let daemon = daemon_with(vec![plugin_with_credential_settings()], Vec::new());
        let url_safe = BTreeSet::new();
        let cx = ctx(&daemon, &url_safe);
        let op = |values: Value| Op::Upsert {
            key: member_key(PLUGIN_SETTINGS_SCOPE, "a@b"),
            id: "a@b".to_owned(),
            wire: object(json!({ "v": 1, "identity": "a@b", "values": values })),
            existing: false,
            credentials: Map::new(),
        };

        let outcome = PluginSettings
            .apply(
                &cx,
                &op(json!({
                    "token": "cloud-token", "download_dir": "/cloud/dir",
                    "private_note": "cloud-note", "quality": "720p", "region": "jp",
                    "not_in_schema": "x"
                })),
            )
            .await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        let updates = daemon.called(method::DAEMON_PLUGIN_UPDATE_SETTINGS);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["identity"], json!("a@b"));
        assert_eq!(updates[0]["entries"], json!({ "quality": "720p" }));

        // 云端只剩凭据类 / 未知键:什么都不写。
        let outcome = PluginSettings
            .apply(
                &cx,
                &op(json!({ "token": "cloud-token", "download_dir": "/cloud/dir", "not_in_schema": "x" })),
            )
            .await;
        assert_eq!(outcome, Outcome::Applied { changed: false });
        assert_eq!(
            daemon.called(method::DAEMON_PLUGIN_UPDATE_SETTINGS).len(),
            1
        );
    }

    #[tokio::test]
    async fn shared_credential_settings_travel_with_their_keys_and_are_applied_only_when_listed() {
        let daemon = daemon_with(vec![plugin_with_credential_settings()], Vec::new());
        let url_safe = BTreeSet::new();
        let sharing = Ctx {
            policy: SyncCollectionPolicyDto {
                sync_credentials: true,
                ..SyncCollectionPolicyDto::default()
            },
            ..ctx(&daemon, &url_safe)
        };
        let settings = PluginSettings
            .observe(&sharing)
            .await
            .expect("observe settings");
        let mut shared = settings.members[0].shared.clone();
        assert_eq!(
            shared["values"],
            json!({
                "token": "hunter2-secret", "private_note": "note-secret",
                "quality": "1080p", "region": "jp"
            })
        );
        assert_eq!(shared["secret_keys"], json!(["private_note", "token"]));

        // 关闭「同时同步凭据」时清除云端副本:凭据类键连同清单一起移除,其余配置保留。
        assert!(PluginSettings.remove_credentials(&mut shared, false));
        assert_eq!(
            Value::Object(shared),
            json!({ "v": 1, "identity": "a@b", "values": { "quality": "1080p", "region": "jp" } })
        );

        // 接收方(未开启)只写清单里列出、且非空的凭据类键;文件夹与未列出的键不写。
        let cx = ctx(&daemon, &url_safe);
        let op = |values: Value| Op::Upsert {
            key: member_key(PLUGIN_SETTINGS_SCOPE, "a@b"),
            id: "a@b".to_owned(),
            wire: object(json!({
                "v": 1, "identity": "a@b", "values": values,
                "secret_keys": ["token", "download_dir"]
            })),
            existing: true,
            credentials: Map::new(),
        };
        let outcome = PluginSettings
            .apply(
                &cx,
                &op(json!({
                    "token": "cloud-token", "private_note": "cloud-note",
                    "download_dir": "/cloud/dir", "quality": "1080p"
                })),
            )
            .await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        let updates = daemon.called(method::DAEMON_PLUGIN_UPDATE_SETTINGS);
        assert_eq!(updates[0]["entries"], json!({ "token": "cloud-token" }));

        // 上传方清空了凭据:空值不清掉接收方自己的。
        let outcome = PluginSettings.apply(&cx, &op(json!({ "token": "" }))).await;
        assert_eq!(outcome, Outcome::Applied { changed: false });
    }

    // ---- 不可观察 / 不可同步的插件 ----

    #[tokio::test]
    async fn failed_and_unsyncable_plugins_keep_their_settings_records_untouched() {
        let mut broken = plugin_with_settings("bad@x", "market");
        broken["loadStatus"] = json!("Failed");
        let daemon = daemon_with(
            vec![
                broken,
                plugin_with_settings("dev@x", "dev"),
                plugin_json("loc@x", "local", "1.0.0"),
                plugin_with_settings("ok@x", "market"),
            ],
            Vec::new(),
        );
        let url_safe = BTreeSet::new();
        let cx = ctx(&daemon, &url_safe);

        let obs = PluginSettings.observe(&cx).await.expect("observe settings");
        let statuses: Vec<(&str, MemberStatus)> = obs
            .members
            .iter()
            .map(|member| (member.id.as_str(), member.status))
            .collect();
        assert_eq!(
            statuses,
            [
                ("bad@x", MemberStatus::Unobservable),
                ("dev@x", MemberStatus::Unsyncable("devMode")),
                ("ok@x", MemberStatus::Syncable),
            ],
            "a local package without settings has no row"
        );
        assert_eq!(obs.installed, BTreeSet::from(["ok@x".to_owned()]));

        // 云端有这两个插件的配置,本机也有对账影子:引擎保留影子,不产生任何应用操作。
        let mut state = synced_state();
        let mut keys = Vec::new();
        for identity in ["bad@x", "dev@x"] {
            let key = member_key(PLUGIN_SETTINGS_SCOPE, identity);
            let value = json!({ "v": 1, "identity": identity, "values": { "quality": "1080p" } });
            state
                .sync_entries
                .insert(key.clone(), cloud_entry(value.clone(), 2));
            state.sync_collections.members.insert(
                key.clone(),
                SyncMemberRecord {
                    shadow: value,
                    adopt_next: false,
                    applied_version: 2,
                },
            );
            keys.push(key);
        }
        let plan = plan_scope(
            &mut state,
            &plan_input(PLUGIN_SETTINGS_SCOPE, &PluginSettings, &obs),
        );
        assert!(plan.ops.is_empty(), "{:?}", plan.ops);
        for key in &keys {
            assert!(state.sync_collections.members.contains_key(key), "{key}");
            let entry = &state.sync_entries[key];
            assert!(!entry.dirty && !entry.deleted, "{key}");
        }

        // 即便被直接要求应用,加载失败的插件也不写。
        let op = Op::Upsert {
            key: keys[0].clone(),
            id: "bad@x".to_owned(),
            wire: object(json!({ "v": 1, "identity": "bad@x", "values": { "quality": "720p" } })),
            existing: true,
            credentials: Map::new(),
        };
        assert_eq!(PluginSettings.apply(&cx, &op).await, Outcome::Deferred);
        assert!(
            daemon
                .called(method::DAEMON_PLUGIN_UPDATE_SETTINGS)
                .is_empty()
        );
    }

    // ---- 卸载跟随 ----

    #[tokio::test]
    async fn a_cloud_tombstone_uninstalls_the_market_plugin_and_keeps_its_settings_entry() {
        let daemon = daemon_with(vec![plugin_with_settings("a@b", "market")], Vec::new());
        let url_safe = BTreeSet::new();
        let cx = ctx(&daemon, &url_safe);
        let mut state = synced_state();
        let (install_key, settings_key) = tombstoned_install_with_live_settings(&mut state);

        let obs = Plugins.observe(&cx).await.expect("observe plugins");
        let plan = plan_scope(&mut state, &plan_input(PLUGINS_SCOPE, &Plugins, &obs));
        assert!(
            matches!(plan.ops.as_slice(), [Op::Remove { id, .. }] if id == "a@b"),
            "{:?}",
            plan.ops
        );
        let outcomes = apply_all(&cx, &Plugins, &plan.ops).await;
        assert_eq!(outcomes, [Outcome::Applied { changed: true }]);
        assert_eq!(
            daemon.called(method::DAEMON_PLUGIN_UNINSTALL),
            vec![json!({ "identity": "a@b" })]
        );
        let mut summary = ScopeSummary::default();
        finish_scope(
            &mut state,
            PLUGINS_SCOPE,
            &Plugins,
            &plan.ops,
            outcomes,
            10,
            &mut summary,
        );
        assert_eq!(summary.removed, ["a@b"]);
        assert_eq!(state.sync_collections.history[0].change, "removed");

        // 配置域:插件已卸载,云端配置记录与墓碑互不相干,保持原样,也不会写回本机。
        let obs = PluginSettings.observe(&cx).await.expect("observe settings");
        let plan = plan_scope(
            &mut state,
            &plan_input(PLUGIN_SETTINGS_SCOPE, &PluginSettings, &obs),
        );
        assert!(
            plan.ops.iter().all(|op| matches!(op, Op::Upsert { .. })),
            "{:?}",
            plan.ops
        );
        let outcomes = apply_all(&cx, &PluginSettings, &plan.ops).await;
        assert!(outcomes.iter().all(|outcome| *outcome == Outcome::Deferred));
        assert!(
            daemon
                .called(method::DAEMON_PLUGIN_UPDATE_SETTINGS)
                .is_empty()
        );
        let settings = &state.sync_entries[&settings_key];
        assert!(!settings.deleted && !settings.dirty);
        assert_eq!(settings.value["values"]["quality"], json!("1080p"));
        let install = &state.sync_entries[&install_key];
        assert!(install.deleted && !install.dirty);
    }

    #[tokio::test]
    async fn dev_and_local_plugins_are_not_uninstalled_by_a_tombstone() {
        for origin in ["dev", "local"] {
            let daemon = daemon_with(vec![plugin_with_settings("a@b", origin)], Vec::new());
            let url_safe = BTreeSet::new();
            let cx = ctx(&daemon, &url_safe);
            let mut state = synced_state();
            let (install_key, _) = tombstoned_install_with_live_settings(&mut state);

            let obs = Plugins.observe(&cx).await.expect("observe plugins");
            let plan = plan_scope(&mut state, &plan_input(PLUGINS_SCOPE, &Plugins, &obs));
            assert!(plan.ops.is_empty(), "{origin}: {:?}", plan.ops);

            // 直接要求卸载也被挡住。
            let remove = Op::Remove {
                key: install_key,
                id: "a@b".to_owned(),
            };
            assert_eq!(
                Plugins.apply(&cx, &remove).await,
                Outcome::Deferred,
                "{origin}"
            );
            assert!(
                daemon.called(method::DAEMON_PLUGIN_UNINSTALL).is_empty(),
                "{origin}"
            );
        }
    }

    #[tokio::test]
    async fn a_remote_settings_removal_and_an_absent_plugin_change_nothing_locally() {
        let daemon = daemon_with(vec![plugin_with_settings("a@b", "market")], Vec::new());
        let url_safe = BTreeSet::new();
        let cx = ctx(&daemon, &url_safe);
        let remove = |id: &str| Op::Remove {
            key: member_key(PLUGIN_SETTINGS_SCOPE, id),
            id: id.to_owned(),
        };
        assert_eq!(
            PluginSettings.apply(&cx, &remove("a@b")).await,
            Outcome::Deferred
        );
        assert!(
            daemon
                .called(method::DAEMON_PLUGIN_UPDATE_SETTINGS)
                .is_empty()
        );
        assert!(daemon.called(method::DAEMON_PLUGIN_UNINSTALL).is_empty());

        // 本机已经没有这个插件:卸载算已处理,不报错。
        let removal = Op::Remove {
            key: member_key(PLUGINS_SCOPE, "gone@x"),
            id: "gone@x".to_owned(),
        };
        assert_eq!(
            Plugins.apply(&cx, &removal).await,
            Outcome::Applied { changed: false }
        );
        assert!(daemon.called(method::DAEMON_PLUGIN_UNINSTALL).is_empty());
    }
}
