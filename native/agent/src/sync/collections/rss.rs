//! RSS 订阅集合(`rss.sources`,设计 §2.5)。
//!
//! 共享:订阅的顺序 / 筛选 / 间隔 / 开关等;设备:`save_dir` / `queue_id`;凭据:`cookies` /
//! `proxy_url` / 非内置 provider 的 `provider_config`,以及判定为含凭据的 `url`(见
//! [`url_may_carry_credentials`])。设备字段永不上云;凭据只在本机开启「同时同步凭据」时上云,
//! 其他设备收到非空值即应用。

use std::collections::BTreeSet;

use async_trait::async_trait;
use fluxdown_protocol::method;
use fluxdown_protocol::sync_collections::{
    RSS_SOURCES_SCOPE, member_key, url_may_carry_credentials,
};
use fluxdown_protocol::{ApplicationErrorCode, PluginDto};
use serde_json::{Map, Value, json};

use super::{
    Collection, CollectionError, Ctx, LocalMember, MemberStatus, NewMember, Observation, Op,
    Outcome, WIRE_VERSION, credential, failed, has_value, host_of, is_unsupported,
    missing_credentials, observe_error, overlay, project, rpc_typed, set_needs, text, withhold,
};
use crate::state::{PersistedSyncEntry, SyncMemberRecord};

pub(in crate::sync) struct Rss;

/// 内置 provider id(缺省来源)。
const BUILTIN_PROVIDER: &str = "rss";

/// 共享字段:`(线上名, daemon 字段名)`。
const SHARED: &[(&str, &str)] = &[
    ("source_id", "sourceId"),
    ("name", "name"),
    ("provider_id", "providerId"),
    ("url", "url"),
    ("enabled", "enabled"),
    ("auto_download", "autoDownload"),
    ("start_paused", "startPaused"),
    ("interval_minutes", "intervalMinutes"),
    ("include_pattern", "includePattern"),
    ("exclude_pattern", "excludePattern"),
    ("use_regex", "useRegex"),
    ("smart_episode", "smartEpisode"),
    ("size_min_bytes", "sizeMinBytes"),
    ("size_max_bytes", "sizeMaxBytes"),
    ("send_referer", "sendReferer"),
    ("notify_on_download", "notifyOnDownload"),
    ("max_per_fetch", "maxPerFetch"),
    ("user_agent", "userAgent"),
];

/// 凭据字段:`(线上名 = 补填值名, daemon 字段名)`。
const CREDENTIALS: &[(&str, &str)] = &[
    ("url", "url"),
    ("cookies", "cookies"),
    ("proxy_url", "proxyUrl"),
    ("provider_config", "providerConfig"),
];

fn provider_of(map: &Map<String, Value>) -> &str {
    let provider = text(map, "providerId");
    if provider.is_empty() {
        BUILTIN_PROVIDER
    } else {
        provider
    }
}

fn position(source: &Map<String, Value>) -> Option<i32> {
    i32::try_from(source.get("position")?.as_u64()?).ok()
}

/// 旧客户端没有跟踪顺序。首次观察把本机值记入影子，避免把升级误当成用户重排。
/// 只有最新云端记录已经应用且仍缺顺序时，才用本机值补齐云端记录。
pub(super) fn reconcile_position(
    record: &mut SyncMemberRecord,
    cloud: Option<&PersistedSyncEntry>,
    current: &Map<String, Value>,
) -> Option<i32> {
    let current_position = position(current)?;
    let cloud_position = cloud
        .and_then(|entry| entry.value.as_object())
        .and_then(position);
    if let Some(shadow) = record.shadow.as_object_mut()
        && position(shadow).is_none()
    {
        shadow.insert("position".to_owned(), Value::from(current_position));
        if cloud_position.is_some_and(|remote| remote != current_position) {
            // 即使旧版已确认此版本，也还没有应用其中的顺序。
            record.applied_version = 0;
        }
    }
    (cloud_position.is_none() && cloud.is_some_and(|entry| entry.version == record.applied_version))
        .then_some(current_position)
}

pub(super) fn creates_without_position(op: &Op) -> bool {
    matches!(op, Op::Upsert { wire, existing: false, .. } if position(wire).is_none())
}

async fn list_sources(ctx: &Ctx<'_>) -> Result<Vec<Map<String, Value>>, CollectionError> {
    let sources: Vec<Value> = rpc_typed(ctx.daemon, method::DAEMON_RSS_LIST_SOURCES, None)
        .await
        .map_err(|error| observe_error("listing RSS sources", &error))?;
    Ok(sources
        .into_iter()
        .filter_map(|source| match source {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .collect())
}

/// 本机可用的订阅 provider:内置 + 已启用插件声明的。插件系统不可用时只有内置。
async fn available_providers(ctx: &Ctx<'_>) -> Result<BTreeSet<String>, CollectionError> {
    let mut providers = BTreeSet::from([BUILTIN_PROVIDER.to_owned()]);
    match rpc_typed::<Vec<PluginDto>>(ctx.daemon, method::DAEMON_PLUGIN_LIST, None).await {
        Ok(plugins) => {
            for plugin in plugins.into_iter().filter(|plugin| plugin.enabled) {
                providers.extend(plugin.subscription_provider_ids);
            }
        }
        Err(error) if is_unsupported(&error) => {}
        Err(error) => return Err(observe_error("listing plugins for RSS providers", &error)),
    }
    Ok(providers)
}

fn local_member(ctx: &Ctx<'_>, source: &Map<String, Value>) -> Option<LocalMember> {
    let id = text(source, "sourceId");
    if id.is_empty() {
        return None;
    }
    let key = member_key(RSS_SOURCES_SCOPE, id);
    let url = text(source, "url");
    let share_credentials = ctx.policy.sync_credentials;
    let url_withheld =
        !share_credentials && url_may_carry_credentials(url) && !ctx.url_safe.contains(&key);
    let mut shared = project(source, SHARED);
    if let Some(position) = position(source) {
        shared.insert("position".to_owned(), Value::from(position));
    }
    shared.insert("v".to_owned(), Value::from(WIRE_VERSION));
    let mut needs = BTreeSet::new();
    if url_withheld {
        shared.remove("url");
        needs.insert("url");
    }
    let builtin = provider_of(source) == BUILTIN_PROVIDER;
    for (wire_name, local_name) in CREDENTIALS.iter().filter(|(name, _)| *name != "url") {
        // 内置 provider 的配置不是凭据,也不同步。
        if *wire_name == "provider_config" && builtin {
            continue;
        }
        if share_credentials {
            // 空值也上传:本机清掉凭据后云端旧值随之清空,接收方遇到空值保留自己的。
            if let Some(value) = source.get(*local_name) {
                shared.insert((*wire_name).to_owned(), value.clone());
            }
        } else if !text(source, local_name).is_empty() {
            needs.insert(*wire_name);
        }
    }
    if !ctx.policy.rss_auto_download {
        // 设备字段:不上云,也不因本机值而产生回推。
        shared.remove("auto_download");
    }
    let has_local_fields = !needs.is_empty();
    set_needs(&mut shared, needs);
    let name = text(source, "name");
    let label = if name.is_empty() {
        host_of(url)
    } else {
        name.to_owned()
    };
    Some(LocalMember {
        id: id.to_owned(),
        label,
        shared,
        status: MemberStatus::Syncable,
        has_local_fields,
        consent_pending: false,
    })
}

#[async_trait]
impl Collection for Rss {
    fn scope(&self) -> &'static str {
        RSS_SOURCES_SCOPE
    }

    fn member_id(&self, wire: &Map<String, Value>) -> Option<String> {
        Some(text(wire, "source_id").to_owned()).filter(|id| !id.is_empty())
    }

    fn wire_label(&self, wire: &Map<String, Value>) -> String {
        let name = text(wire, "name");
        if name.is_empty() {
            let host = host_of(text(wire, "url"));
            if host.is_empty() {
                text(wire, "source_id").to_owned()
            } else {
                host
            }
        } else {
            name.to_owned()
        }
    }

    fn required_credentials(&self) -> &'static [&'static str] {
        &["url"]
    }

    async fn observe(&self, ctx: &Ctx<'_>) -> Result<Observation, CollectionError> {
        let sources = list_sources(ctx).await?;
        let providers = available_providers(ctx).await?;
        Ok(Observation {
            members: sources
                .iter()
                .filter_map(|source| local_member(ctx, source))
                .collect(),
            explicit_removals: None,
            providers,
            installed: BTreeSet::new(),
        })
    }

    fn classify_new(&self, wire: &Map<String, Value>, obs: &Observation) -> NewMember {
        let provider = match text(wire, "provider_id") {
            "" => BUILTIN_PROVIDER,
            provider => provider,
        };
        if !obs.providers.contains(provider) {
            return NewMember::NeedsPlugin;
        }
        let mut missing = missing_credentials(wire);
        if !has_value(wire, "url") && !missing.iter().any(|name| name == "url") {
            missing.push("url".to_owned());
        }
        if missing.is_empty() {
            NewMember::Ready
        } else {
            NewMember::Credentials { missing }
        }
    }

    async fn apply(&self, ctx: &Ctx<'_>, op: &Op) -> Outcome {
        match op {
            Op::Upsert {
                id,
                wire,
                existing,
                credentials,
                ..
            } => {
                if *existing {
                    update(ctx, id, wire).await
                } else {
                    create(ctx, id, wire, credentials).await
                }
            }
            Op::Remove { id, .. } => remove(ctx, id).await,
        }
    }

    fn remove_credentials(&self, wire: &mut Map<String, Value>, url_safe: bool) -> bool {
        let mut names = vec!["cookies", "proxy_url", "provider_config"];
        if !url_safe && url_may_carry_credentials(text(wire, "url")) {
            names.push("url");
        }
        withhold(wire, &names)
    }
}

/// 把云端共享字段写进已有订阅;设备字段保持本机值。凭据只在云端带了非空值时写入。
async fn update(ctx: &Ctx<'_>, id: &str, wire: &Map<String, Value>) -> Outcome {
    let sources = match list_sources(ctx).await {
        Ok(sources) => sources,
        Err(CollectionError::Unsupported) => return Outcome::Unsupported("featureMissing"),
        Err(CollectionError::Unavailable(reason)) => return Outcome::Failed(reason),
    };
    let Some(mut local) = sources
        .into_iter()
        .find(|source| text(source, "sourceId") == id)
    else {
        return Outcome::Deferred;
    };
    let mut fields: Vec<(&str, &str)> = SHARED.to_vec();
    // 本机把「自动下载」变为设备字段时不写入;云端不带 `url`(含凭据)时本机地址保持不变,
    // `overlay` 只覆盖线上值里存在的字段。
    if !ctx.policy.rss_auto_download {
        fields.retain(|(wire_name, _)| *wire_name != "auto_download");
    }
    // 本机判定含凭据(且用户没标「地址不含凭据」)的地址,不被云端一个不含凭据的地址覆盖;云端地址本身
    // 带凭据说明是别的设备开启「同时同步凭据」有意共享的,照常应用。
    let local_url = text(&local, "url");
    if url_may_carry_credentials(local_url)
        && !ctx.url_safe.contains(&member_key(RSS_SOURCES_SCOPE, id))
        && !url_may_carry_credentials(text(wire, "url"))
    {
        fields.retain(|(wire_name, _)| *wire_name != "url");
    }
    fields.extend(
        CREDENTIALS
            .iter()
            .filter(|(name, _)| *name != "url" && has_value(wire, name))
            .copied(),
    );
    let order_changed = position(wire).filter(|remote| position(&local) != Some(*remote));
    let fields_changed = overlay(&mut local, &fields, wire);
    if let Some(position) = order_changed {
        local.insert("syncedPosition".to_owned(), Value::from(position));
    } else if !fields_changed {
        return Outcome::Applied { changed: false };
    }
    match ctx
        .daemon
        .rpc(method::DAEMON_RSS_UPDATE_SOURCE, Some(Value::Object(local)))
        .await
    {
        Ok(_) => Outcome::Applied { changed: true },
        Err(error) => failed("updating an RSS source", &error),
    }
}

/// 用同一个 id 创建订阅(云端新成员 / 补填凭据后)。`seeded` 由引擎置 false:首轮只标 `SeedSkipped`,
/// 不会重下历史条目。
async fn create(
    ctx: &Ctx<'_>,
    id: &str,
    wire: &Map<String, Value>,
    credentials: &Map<String, Value>,
) -> Outcome {
    let mut source = Map::new();
    for (wire_name, local_name) in SHARED {
        if let Some(value) = wire.get(*wire_name) {
            source.insert((*local_name).to_owned(), value.clone());
        }
    }
    // 用户补填的值优先,其次是别的设备随订阅共享的凭据。
    for (name, local_name) in CREDENTIALS {
        let value = credential(credentials, name)
            .or_else(|| Some(text(wire, name)).filter(|value| !value.is_empty()));
        if let Some(value) = value {
            source.insert((*local_name).to_owned(), Value::from(value));
        }
    }
    source.insert("sourceId".to_owned(), Value::from(id));
    if let Some(position) = position(wire) {
        source.insert("syncedPosition".to_owned(), Value::from(position));
    }
    if text(&source, "url").is_empty() {
        return Outcome::Deferred;
    }
    if !ctx.policy.rss_auto_download {
        source.insert("autoDownload".to_owned(), Value::Bool(false));
    }
    match ctx
        .daemon
        .rpc(
            method::DAEMON_RSS_CREATE_SOURCE,
            Some(Value::Object(source)),
        )
        .await
    {
        Ok(_) => Outcome::Applied { changed: true },
        Err(error) => failed("creating an RSS source", &error),
    }
}

async fn remove(ctx: &Ctx<'_>, id: &str) -> Outcome {
    match ctx
        .daemon
        .rpc(
            method::DAEMON_RSS_DELETE_SOURCE,
            Some(json!({ "sourceId": id })),
        )
        .await
    {
        Ok(_) => Outcome::Applied { changed: true },
        Err(error) if error.code == ApplicationErrorCode::NotFound => {
            Outcome::Applied { changed: false }
        }
        Err(error) => failed("deleting an RSS source", &error),
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::SyncCollectionPolicyDto;

    use super::super::test_support::{ScriptedDaemon, ctx, synced_state};
    use super::super::{Mode, PlanInput, plan_scope};
    use super::*;
    use crate::state::AgentState;

    fn credentialed_source() -> Value {
        json!({
            "sourceId": "s1", "name": "Feed", "enabled": true, "intervalMinutes": 30,
            "url": "https://x.example/feed?token=abcdef0123456789",
            "cookies": "sid=secret-cookie",
            "proxyUrl": "socks5://user:pass@proxy.example:1080",
            "providerId": "acme", "providerConfig": "{\"apiKey\":\"secret-key\"}",
            "saveDir": "/downloads/private-dir", "position": 9
        })
    }

    async fn observe_and_plan(daemon: &ScriptedDaemon, state: &mut AgentState) {
        let url_safe = BTreeSet::new();
        let obs = Rss
            .observe(&ctx(daemon, &url_safe))
            .await
            .expect("observe RSS sources");
        let input = PlanInput {
            scope: RSS_SOURCES_SCOPE,
            col: &Rss,
            obs: &obs,
            policy: SyncCollectionPolicyDto::default(),
            edited_at: 1,
            mode: Mode::Normal,
        };
        plan_scope(state, &input);
    }

    #[tokio::test]
    async fn credentials_and_device_fields_never_reach_the_pushed_value() {
        let daemon = ScriptedDaemon::default();
        daemon
            .sources
            .lock()
            .expect("sources lock")
            .push(credentialed_source());
        let mut state = synced_state();
        observe_and_plan(&daemon, &mut state).await;

        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let entry = &state.sync_entries[&key];
        assert!(entry.dirty, "the member is pushed");
        for withheld in [
            "url",
            "cookies",
            "proxy_url",
            "provider_config",
            "save_dir",
            "queue_id",
        ] {
            assert!(entry.value.get(withheld).is_none(), "{withheld}");
        }
        assert_eq!(
            entry.value["needs"],
            json!(["cookies", "provider_config", "proxy_url", "url"])
        );
        assert_eq!(entry.value["name"], json!("Feed"));
        assert_eq!(entry.value["position"], json!(9));
        let pushed = entry.value.to_string();
        for secret in [
            "token=",
            "abcdef0123456789",
            "secret-cookie",
            "user:pass",
            "secret-key",
            "private-dir",
        ] {
            assert!(!pushed.contains(secret), "{secret}");
        }
        assert!(state.sync_runtime.members[&key].has_local_fields);
    }

    #[tokio::test]
    async fn a_url_marked_credential_free_is_shared_and_needs_is_an_empty_list() {
        let daemon = ScriptedDaemon::default();
        daemon.sources.lock().expect("sources lock").push(json!({
            "sourceId": "s1", "name": "Feed",
            "url": "https://x.example/feed?token=abcdef0123456789"
        }));
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let url_safe = BTreeSet::from([key]);
        let obs = Rss
            .observe(&ctx(&daemon, &url_safe))
            .await
            .expect("observe RSS sources");
        let shared = &obs.members[0].shared;
        assert_eq!(
            shared["url"],
            json!("https://x.example/feed?token=abcdef0123456789")
        );
        assert_eq!(shared["needs"], json!([]));
        assert!(!obs.members[0].has_local_fields);
    }

    #[tokio::test]
    async fn clearing_a_credential_pushes_an_empty_needs_list() {
        let daemon = ScriptedDaemon::default();
        daemon
            .sources
            .lock()
            .expect("sources lock")
            .push(credentialed_source());
        let mut state = synced_state();
        observe_and_plan(&daemon, &mut state).await;
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        assert_eq!(
            state.sync_entries[&key].value["needs"]
                .as_array()
                .map(Vec::len),
            Some(4)
        );

        // 用户清掉全部凭据:换成不含凭据的地址、去掉 cookies / 代理 / provider 配置。
        state.sync_entries.get_mut(&key).expect("entry").dirty = false;
        *daemon.sources.lock().expect("sources lock") = vec![json!({
            "sourceId": "s1", "name": "Feed", "enabled": true, "intervalMinutes": 30,
            "url": "https://example.com/feed.xml", "providerId": "acme"
        })];
        observe_and_plan(&daemon, &mut state).await;

        let entry = &state.sync_entries[&key];
        assert!(entry.dirty, "the cleared credentials are pushed");
        assert_eq!(entry.value["needs"], json!([]));
        assert_eq!(entry.value["url"], json!("https://example.com/feed.xml"));
        assert!(entry.value.get("cookies").is_none());
    }

    #[tokio::test]
    async fn a_synced_update_keeps_the_local_credentialed_url_and_cookies() {
        let daemon = ScriptedDaemon::default();
        daemon
            .sources
            .lock()
            .expect("sources lock")
            .push(credentialed_source());
        let wire = json!({
            "v": 1, "source_id": "s1", "name": "Renamed",
            "url": "https://other.example/feed.xml", "interval_minutes": 60
        });
        let wire = wire.as_object().cloned().unwrap_or_default();
        let url_safe = BTreeSet::new();
        let outcome = update(&ctx(&daemon, &url_safe), "s1", &wire).await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        let updated = daemon.called(method::DAEMON_RSS_UPDATE_SOURCE);
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0]["name"], json!("Renamed"));
        assert_eq!(updated[0]["intervalMinutes"], json!(60));
        assert_eq!(updated[0]["position"], json!(9));
        assert!(updated[0].get("syncedPosition").is_none());
        assert_eq!(
            updated[0]["url"],
            json!("https://x.example/feed?token=abcdef0123456789")
        );
        assert_eq!(updated[0]["cookies"], json!("sid=secret-cookie"));
        assert_eq!(
            updated[0]["proxyUrl"],
            json!("socks5://user:pass@proxy.example:1080")
        );
    }

    #[tokio::test]
    async fn rss_order_only_updates_the_explicit_sync_position() {
        let daemon = ScriptedDaemon::default();
        daemon
            .sources
            .lock()
            .expect("sources lock")
            .push(credentialed_source());
        let url_safe = BTreeSet::new();
        let ctx = ctx(&daemon, &url_safe);
        for invalid in [json!(null), json!(-1), json!(1.5), json!(2147483648_u64)] {
            let wire = Map::from_iter([("position".to_owned(), invalid)]);
            assert_eq!(
                update(&ctx, "s1", &wire).await,
                Outcome::Applied { changed: false }
            );
        }
        let wire = Map::from_iter([("position".to_owned(), json!(0))]);
        assert_eq!(
            update(&ctx, "s1", &wire).await,
            Outcome::Applied { changed: true }
        );
        let updated = daemon.called(method::DAEMON_RSS_UPDATE_SOURCE);
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0]["syncedPosition"], json!(0));
        assert_eq!(updated[0]["saveDir"], json!("/downloads/private-dir"));
    }

    fn sharing_ctx<'a>(daemon: &'a ScriptedDaemon, url_safe: &'a BTreeSet<String>) -> Ctx<'a> {
        Ctx {
            policy: SyncCollectionPolicyDto {
                sync_credentials: true,
                ..SyncCollectionPolicyDto::default()
            },
            ..ctx(daemon, url_safe)
        }
    }

    #[tokio::test]
    async fn shared_credentials_reach_a_new_device_without_a_draft() {
        let daemon = ScriptedDaemon::default();
        daemon
            .sources
            .lock()
            .expect("sources lock")
            .push(credentialed_source());
        let url_safe = BTreeSet::new();
        let obs = Rss
            .observe(&sharing_ctx(&daemon, &url_safe))
            .await
            .expect("observe RSS sources");
        let member = &obs.members[0];
        assert_eq!(member.shared["needs"], json!([]));
        assert!(!member.has_local_fields);
        assert_eq!(
            member.shared["url"],
            json!("https://x.example/feed?token=abcdef0123456789")
        );
        assert_eq!(member.shared["cookies"], json!("sid=secret-cookie"));
        assert!(member.shared.get("save_dir").is_none());

        // 另一台设备(未开启)收到即可直接创建,带上全部凭据。
        let receiver = ScriptedDaemon::default();
        let available = Observation {
            providers: BTreeSet::from(["acme".to_owned()]),
            ..Observation::default()
        };
        assert_eq!(
            Rss.classify_new(&member.shared, &available),
            NewMember::Ready
        );
        let outcome = create(
            &ctx(&receiver, &url_safe),
            "s1",
            &member.shared,
            &Map::new(),
        )
        .await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        let created = receiver.called(method::DAEMON_RSS_CREATE_SOURCE);
        assert_eq!(created[0]["cookies"], json!("sid=secret-cookie"));
        assert_eq!(
            created[0]["proxyUrl"],
            json!("socks5://user:pass@proxy.example:1080")
        );
        assert_eq!(
            created[0]["providerConfig"],
            json!("{\"apiKey\":\"secret-key\"}")
        );
    }

    #[tokio::test]
    async fn a_device_that_does_not_share_keeps_credentials_another_device_shared() {
        let daemon = ScriptedDaemon::default();
        daemon
            .sources
            .lock()
            .expect("sources lock")
            .push(credentialed_source());
        let url_safe = BTreeSet::new();
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        // 云端是开启共享的设备推的值;本机(未开启)已应用过它,影子是本机投影。
        let shared = Rss
            .observe(&sharing_ctx(&daemon, &url_safe))
            .await
            .expect("observe")
            .members[0]
            .shared
            .clone();
        let own = Rss
            .observe(&ctx(&daemon, &url_safe))
            .await
            .expect("observe")
            .members[0]
            .shared
            .clone();
        let mut state = synced_state();
        state.sync_entries.insert(
            key.clone(),
            super::super::test_support::cloud_entry(Value::Object(shared), 3),
        );
        state.sync_collections.members.insert(
            key.clone(),
            crate::state::SyncMemberRecord {
                shadow: Value::Object(own),
                adopt_next: false,
                applied_version: 3,
            },
        );

        // 本机只改了名字。
        let mut renamed = credentialed_source();
        renamed["name"] = json!("Renamed");
        *daemon.sources.lock().expect("sources lock") = vec![renamed];
        observe_and_plan(&daemon, &mut state).await;

        let entry = &state.sync_entries[&key];
        assert!(entry.dirty);
        assert_eq!(entry.value["name"], json!("Renamed"));
        assert_eq!(
            entry.value["url"],
            json!("https://x.example/feed?token=abcdef0123456789")
        );
        assert_eq!(entry.value["cookies"], json!("sid=secret-cookie"));
        assert_eq!(
            super::super::missing_credentials(entry.value.as_object().expect("object")),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn turning_sharing_off_purges_the_cloud_copy() {
        let daemon = ScriptedDaemon::default();
        daemon
            .sources
            .lock()
            .expect("sources lock")
            .push(credentialed_source());
        let url_safe = BTreeSet::new();
        let shared = Rss
            .observe(&sharing_ctx(&daemon, &url_safe))
            .await
            .expect("observe")
            .members[0]
            .shared
            .clone();
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let mut state = synced_state();
        state.sync_entries.insert(
            key.clone(),
            super::super::test_support::cloud_entry(Value::Object(shared), 3),
        );
        assert!(super::super::purge_credentials(
            &mut state,
            RSS_SOURCES_SCOPE,
            9
        ));
        let entry = &state.sync_entries[&key];
        assert!(entry.dirty);
        assert_eq!(entry.edited_at_ms, Some(9));
        assert_eq!(
            entry.value["needs"],
            json!(["cookies", "provider_config", "proxy_url", "url"])
        );
        let pushed = entry.value.to_string();
        for secret in [
            "abcdef0123456789",
            "secret-cookie",
            "user:pass",
            "secret-key",
        ] {
            assert!(!pushed.contains(secret), "{secret}");
        }
        assert!(!super::super::purge_credentials(
            &mut state,
            RSS_SOURCES_SCOPE,
            10
        ));
    }

    #[tokio::test]
    async fn a_synced_update_applies_shared_credentials_but_not_empty_ones() {
        let daemon = ScriptedDaemon::default();
        daemon
            .sources
            .lock()
            .expect("sources lock")
            .push(credentialed_source());
        let wire = json!({
            "v": 1, "source_id": "s1", "name": "Feed",
            "url": "https://x.example/feed?token=fedcba9876543210",
            "cookies": "sid=new-cookie", "proxy_url": "", "needs": []
        });
        let wire = wire.as_object().cloned().unwrap_or_default();
        let url_safe = BTreeSet::new();
        let outcome = update(&ctx(&daemon, &url_safe), "s1", &wire).await;
        assert_eq!(outcome, Outcome::Applied { changed: true });
        let updated = daemon.called(method::DAEMON_RSS_UPDATE_SOURCE);
        assert_eq!(
            updated[0]["url"],
            json!("https://x.example/feed?token=fedcba9876543210")
        );
        assert_eq!(updated[0]["cookies"], json!("sid=new-cookie"));
        assert_eq!(
            updated[0]["proxyUrl"],
            json!("socks5://user:pass@proxy.example:1080")
        );
    }
}
