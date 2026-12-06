//! Webhook 端点集合(`webhooks.endpoints`,设计 §2.5)。
//!
//! 端点存在 daemon 配置 `webhook.endpoints`(JSON 数组)。共享:`id` `name` `preset` `enabled`
//! `events` `body_template` `allow_http` `use_proxy`;设备:`queue_id`;凭据:`url` `headers`
//! `sign_secret`(只在本机开启「同时同步凭据」时上云,否则新成员进入待补填)。成员合并进本机数组:
//! 保持本机顺序,新成员追加,经 `daemon.config.patch` 带 `expectedRevision` 写回。

use std::collections::BTreeSet;

use async_trait::async_trait;
use fluxdown_protocol::method;
use fluxdown_protocol::sync_collections::WEBHOOK_ENDPOINTS_SCOPE;
use fluxdown_protocol::{ApplicationErrorCode, DaemonConfigPatch, DaemonConfigSnapshot};
use serde_json::{Map, Value};

use super::{
    Collection, CollectionError, Ctx, LocalMember, MemberStatus, NewMember, Observation, Op,
    Outcome, WIRE_VERSION, credential, failed, has_value, host_of, missing_credentials,
    observe_error, overlay, project, rpc_typed, set_needs, text, withhold,
};

pub(in crate::sync) struct Webhooks;

const CONFIG_KEY: &str = "webhook.endpoints";

const SHARED: &[(&str, &str)] = &[
    ("id", "id"),
    ("name", "name"),
    ("preset", "preset"),
    ("enabled", "enabled"),
    ("events", "events"),
    ("body_template", "bodyTemplate"),
    ("allow_http", "allowHttp"),
    ("use_proxy", "useProxy"),
];

/// 凭据字段:`(线上名 = 补填值名, 本机字段名)`。
const CREDENTIALS: &[(&str, &str)] = &[
    ("url", "url"),
    ("headers", "headers"),
    ("sign_secret", "signSecret"),
];

/// 读配置里的端点数组与 revision。配置不是合法数组一律报错:绝不把读不懂的配置当成「没有端点」。
async fn read_endpoints(ctx: &Ctx<'_>) -> Result<(u64, Vec<Value>), CollectionError> {
    let snapshot: DaemonConfigSnapshot = rpc_typed(ctx.daemon, method::DAEMON_CONFIG_GET, None)
        .await
        .map_err(|error| observe_error("reading webhook endpoints", &error))?;
    let raw = snapshot.values.get(CONFIG_KEY).map_or("", String::as_str);
    if raw.trim().is_empty() {
        return Ok((snapshot.revision, Vec::new()));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(items)) => Ok((snapshot.revision, items)),
        Ok(_) | Err(_) => Err(CollectionError::Unavailable(
            "webhook endpoints config is not a JSON array".to_owned(),
        )),
    }
}

fn local_member(endpoint: &Map<String, Value>, share_credentials: bool) -> Option<LocalMember> {
    let id = text(endpoint, "id");
    if id.is_empty() {
        return None;
    }
    let mut shared = project(endpoint, SHARED);
    shared.insert("v".to_owned(), Value::from(WIRE_VERSION));
    let mut needs = BTreeSet::new();
    if share_credentials {
        // 空值也上传:本机清掉请求头 / 密钥后云端旧值随之清空,接收方遇到空值保留自己的。
        shared.extend(project(endpoint, CREDENTIALS));
    } else {
        needs.insert("url");
        if endpoint
            .get("headers")
            .and_then(Value::as_object)
            .is_some_and(|headers| !headers.is_empty())
        {
            needs.insert("headers");
        }
        if !text(endpoint, "signSecret").is_empty() {
            needs.insert("sign_secret");
        }
    }
    set_needs(&mut shared, needs);
    let name = text(endpoint, "name");
    let label = if name.is_empty() {
        host_of(text(endpoint, "url"))
    } else {
        name.to_owned()
    };
    Some(LocalMember {
        id: id.to_owned(),
        label,
        shared,
        status: MemberStatus::Syncable,
        has_local_fields: !share_credentials,
        consent_pending: false,
    })
}

#[async_trait]
impl Collection for Webhooks {
    fn scope(&self) -> &'static str {
        WEBHOOK_ENDPOINTS_SCOPE
    }

    fn member_id(&self, wire: &Map<String, Value>) -> Option<String> {
        Some(text(wire, "id").to_owned()).filter(|id| !id.is_empty())
    }

    fn wire_label(&self, wire: &Map<String, Value>) -> String {
        let name = text(wire, "name");
        if name.is_empty() {
            text(wire, "id").to_owned()
        } else {
            name.to_owned()
        }
    }

    fn required_credentials(&self) -> &'static [&'static str] {
        &["url"]
    }

    async fn observe(&self, ctx: &Ctx<'_>) -> Result<Observation, CollectionError> {
        let (_, endpoints) = read_endpoints(ctx).await?;
        let share_credentials = ctx.policy.sync_credentials;
        Ok(Observation {
            members: endpoints
                .iter()
                .filter_map(Value::as_object)
                .filter_map(|endpoint| local_member(endpoint, share_credentials))
                .collect(),
            explicit_removals: None,
            providers: BTreeSet::new(),
            installed: BTreeSet::new(),
        })
    }

    fn classify_new(&self, wire: &Map<String, Value>, _obs: &Observation) -> NewMember {
        // 端点地址是凭据:云端值没带(来源设备未开启「同时同步凭据」)时新设备必须补填。
        let mut missing = missing_credentials(wire);
        if !has_value(wire, "url") && !missing.iter().any(|name| name == "url") {
            missing.insert(0, "url".to_owned());
        }
        if missing.is_empty() {
            NewMember::Ready
        } else {
            NewMember::Credentials { missing }
        }
    }

    async fn apply(&self, ctx: &Ctx<'_>, op: &Op) -> Outcome {
        for attempt in 0..2 {
            let (revision, mut endpoints) = match read_endpoints(ctx).await {
                Ok(read) => read,
                Err(CollectionError::Unsupported) => return Outcome::Unsupported("featureMissing"),
                Err(CollectionError::Unavailable(reason)) => return Outcome::Failed(reason),
            };
            let changed = match mutate(&mut endpoints, op) {
                Ok(changed) => changed,
                Err(outcome) => return outcome,
            };
            if !changed {
                return Outcome::Applied { changed: false };
            }
            let raw = match serde_json::to_string(&Value::Array(endpoints)) {
                Ok(raw) => raw,
                Err(error) => {
                    return Outcome::Failed(format!("encoding webhook endpoints: {error}"));
                }
            };
            let patch = DaemonConfigPatch {
                expected_revision: revision,
                values: std::collections::BTreeMap::from([(CONFIG_KEY.to_owned(), raw)]),
            };
            let params = match serde_json::to_value(patch) {
                Ok(params) => params,
                Err(error) => return Outcome::Failed(format!("encoding config patch: {error}")),
            };
            match ctx
                .daemon
                .rpc(method::DAEMON_CONFIG_PATCH, Some(params))
                .await
            {
                Ok(_) => return Outcome::Applied { changed: true },
                // revision 冲突:别处刚写过配置,重读后重试一次。
                Err(error) if attempt == 0 && error.code == ApplicationErrorCode::Conflict => {}
                Err(error) => return failed("writing webhook endpoints", &error),
            }
        }
        Outcome::Failed("webhook config revision kept changing".to_owned())
    }

    fn remove_credentials(&self, wire: &mut Map<String, Value>, _url_safe: bool) -> bool {
        withhold(wire, &["url", "headers", "sign_secret"])
    }
}

/// 把变更打到端点数组上(保持本机顺序,新成员追加)。返回是否有实际改动;`Err` 是不可应用的结果。
fn mutate(endpoints: &mut Vec<Value>, op: &Op) -> Result<bool, Outcome> {
    match op {
        Op::Upsert {
            id,
            wire,
            existing,
            credentials,
            ..
        } => {
            let position = endpoints
                .iter()
                .position(|item| item.get("id").and_then(Value::as_str) == Some(id));
            match position {
                Some(index) => {
                    let Some(object) = endpoints[index].as_object_mut() else {
                        return Ok(false);
                    };
                    // 凭据只在云端带了非空值时写入(别的设备开启了「同时同步凭据」)。
                    let mut fields = SHARED.to_vec();
                    fields.extend(
                        CREDENTIALS
                            .iter()
                            .filter(|(name, _)| has_value(wire, name))
                            .filter(|(name, _)| {
                                *name != "headers" || shared_headers(wire).is_some()
                            })
                            .copied(),
                    );
                    Ok(overlay(object, &fields, wire))
                }
                None if *existing => Err(Outcome::Deferred),
                None => {
                    // 用户补填的值优先,其次是别的设备随端点共享的凭据。
                    let shared =
                        |name: &str| Some(text(wire, name)).filter(|value| !value.is_empty());
                    let Some(url) = credential(credentials, "url").or_else(|| shared("url")) else {
                        return Err(Outcome::Deferred);
                    };
                    // 用户填了请求头就必须原样生效:填错是拒绝,不能静默建出一个没有鉴权头的端点。
                    let headers = match headers_from(credentials)? {
                        Some(headers) => Some(headers),
                        None => shared_headers(wire),
                    };
                    let mut endpoint = Map::new();
                    for (wire_name, local_name) in SHARED {
                        if let Some(value) = wire.get(*wire_name) {
                            endpoint.insert((*local_name).to_owned(), value.clone());
                        }
                    }
                    endpoint.insert("id".to_owned(), Value::from(id.as_str()));
                    endpoint.insert("url".to_owned(), Value::from(url));
                    if let Some(secret) =
                        credential(credentials, "sign_secret").or_else(|| shared("sign_secret"))
                    {
                        endpoint.insert("signSecret".to_owned(), Value::from(secret));
                    }
                    if let Some(headers) = headers {
                        endpoint.insert("headers".to_owned(), Value::Object(headers));
                    }
                    endpoints.push(Value::Object(endpoint));
                    Ok(true)
                }
            }
        }
        Op::Remove { id, .. } => {
            let before = endpoints.len();
            endpoints.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
            Ok(endpoints.len() != before)
        }
    }
}

/// 补填的请求头:JSON 对象,或 JSON 对象文本(键值都必须是字符串)。未填(缺省 / `null` / 空白文本 /
/// 空对象)为 `Ok(None)`;填了但不是「字符串键值的 JSON 对象」则为 `invalidHeaders`。
fn headers_from(credentials: &Map<String, Value>) -> Result<Option<Map<String, Value>>, Outcome> {
    let invalid = || Outcome::Unsupported("invalidHeaders");
    let object = match credentials.get("headers") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(object)) => object.clone(),
        Some(Value::String(text)) if text.trim().is_empty() => return Ok(None),
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(object)) => object,
            Ok(_) | Err(_) => return Err(invalid()),
        },
        Some(_) => return Err(invalid()),
    };
    if object.values().any(|value| !value.is_string()) {
        return Err(invalid());
    }
    Ok((!object.is_empty()).then_some(object))
}

/// 云端共享的请求头(非空的字符串键值对象);形状不对按毒值丢弃,不影响其余字段。
fn shared_headers(wire: &Map<String, Value>) -> Option<Map<String, Value>> {
    match headers_from(wire) {
        Ok(headers) => headers,
        Err(_) => {
            tracing::warn!("ignoring malformed synced webhook headers");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::super::test_support::{ScriptedDaemon, ctx};
    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn create_op(credentials: Value) -> Op {
        Op::Upsert {
            key: "webhooks.endpoints.test".to_owned(),
            id: "e1".to_owned(),
            wire: object(json!({
                "v": 1, "id": "e1", "name": "Hook", "enabled": true,
                "events": ["task.completed"], "needs": ["headers", "url"]
            })),
            existing: false,
            credentials: object(credentials),
        }
    }

    fn invalid_headers() -> Outcome {
        Outcome::Unsupported("invalidHeaders")
    }

    #[test]
    fn unset_headers_are_none_and_valid_ones_are_kept() {
        for unset in [
            json!({}),
            json!({ "headers": null }),
            json!({ "headers": "" }),
            json!({ "headers": "  \n" }),
            json!({ "headers": {} }),
            json!({ "headers": "{}" }),
        ] {
            assert_eq!(headers_from(&object(unset.clone())), Ok(None), "{unset}");
        }
        let expected = object(json!({ "Authorization": "Bearer x" }));
        for set in [
            json!({ "headers": { "Authorization": "Bearer x" } }),
            json!({ "headers": "{\"Authorization\":\"Bearer x\"}" }),
        ] {
            assert_eq!(
                headers_from(&object(set.clone())),
                Ok(Some(expected.clone())),
                "{set}"
            );
        }
    }

    #[test]
    fn malformed_headers_are_rejected_instead_of_dropped() {
        for bad in [
            json!({ "headers": "not json" }),
            json!({ "headers": "[1]" }),
            json!({ "headers": "\"text\"" }),
            json!({ "headers": "{\"X-Key\":3}" }),
            json!({ "headers": { "X-Key": 3 } }),
            json!({ "headers": { "X-Key": "ok", "X-Other": null } }),
            json!({ "headers": ["a"] }),
            json!({ "headers": 5 }),
        ] {
            assert_eq!(
                headers_from(&object(bad.clone())),
                Err(invalid_headers()),
                "{bad}"
            );
        }
    }

    #[test]
    fn creating_with_bad_headers_leaves_the_endpoints_untouched() {
        let mut endpoints = Vec::new();
        let op = create_op(json!({ "url": "https://hook.example/x", "headers": "not json" }));
        assert_eq!(mutate(&mut endpoints, &op), Err(invalid_headers()));
        assert!(endpoints.is_empty());
    }

    #[test]
    fn creating_applies_the_url_secret_and_header_text() {
        let mut endpoints = Vec::new();
        let op = create_op(json!({
            "url": "https://hook.example/x", "sign_secret": "s3cret",
            "headers": "{\"Authorization\":\"Bearer x\"}"
        }));
        assert_eq!(mutate(&mut endpoints, &op), Ok(true));
        assert_eq!(
            endpoints,
            vec![json!({
                "id": "e1", "name": "Hook", "enabled": true, "events": ["task.completed"],
                "url": "https://hook.example/x", "signSecret": "s3cret",
                "headers": { "Authorization": "Bearer x" }
            })]
        );
    }

    #[tokio::test]
    async fn applying_bad_headers_reports_unsupported_and_writes_no_config() {
        let daemon = ScriptedDaemon::default();
        *daemon.config.lock().expect("config lock") = (
            1,
            BTreeMap::from([(CONFIG_KEY.to_owned(), "[]".to_owned())]),
        );
        let url_safe = BTreeSet::new();
        let cx = ctx(&daemon, &url_safe);
        let bad = create_op(json!({ "url": "https://hook.example/x", "headers": "[1]" }));
        assert_eq!(Webhooks.apply(&cx, &bad).await, invalid_headers());
        assert!(daemon.called(method::DAEMON_CONFIG_PATCH).is_empty());

        let good = create_op(json!({
            "url": "https://hook.example/x", "headers": { "Authorization": "Bearer x" }
        }));
        assert_eq!(
            Webhooks.apply(&cx, &good).await,
            Outcome::Applied { changed: true }
        );
        let patches = daemon.called(method::DAEMON_CONFIG_PATCH);
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0]["expectedRevision"], json!(1));
        let written: Value =
            serde_json::from_str(patches[0]["values"][CONFIG_KEY].as_str().unwrap_or("null"))
                .expect("written endpoints are JSON");
        assert_eq!(
            written[0]["headers"],
            json!({ "Authorization": "Bearer x" })
        );
    }

    #[test]
    fn outbound_members_never_carry_the_url_headers_or_signing_secret() {
        let endpoint = object(json!({
            "id": "e1", "name": "Hook", "enabled": true, "events": ["task.completed"],
            "url": "https://hook.example/private-path",
            "headers": { "Authorization": "Bearer secret-token" },
            "signSecret": "sign-secret", "queueId": "queue-1"
        }));
        let member = local_member(&endpoint, false).expect("member");
        for withheld in [
            "url",
            "headers",
            "sign_secret",
            "signSecret",
            "queue_id",
            "queueId",
        ] {
            assert!(member.shared.get(withheld).is_none(), "{withheld}");
        }
        assert_eq!(
            member.shared["needs"],
            json!(["headers", "sign_secret", "url"])
        );
        let pushed = Value::Object(member.shared).to_string();
        for secret in ["private-path", "secret-token", "sign-secret", "queue-1"] {
            assert!(!pushed.contains(secret), "{secret}");
        }
    }

    #[test]
    fn shared_credentials_create_the_endpoint_without_a_draft() {
        let endpoint = object(json!({
            "id": "e1", "name": "Hook", "enabled": true, "events": ["task.completed"],
            "url": "https://hook.example/private-path",
            "headers": { "Authorization": "Bearer secret-token" },
            "signSecret": "sign-secret", "queueId": "queue-1"
        }));
        let member = local_member(&endpoint, true).expect("member");
        assert_eq!(member.shared["needs"], json!([]));
        assert!(!member.has_local_fields);
        assert!(member.shared.get("queue_id").is_none());
        assert_eq!(
            Webhooks.classify_new(&member.shared, &Observation::default()),
            NewMember::Ready
        );

        let mut endpoints = Vec::new();
        let op = Op::Upsert {
            key: "webhooks.endpoints.test".to_owned(),
            id: "e1".to_owned(),
            wire: member.shared.clone(),
            existing: false,
            credentials: Map::new(),
        };
        assert_eq!(mutate(&mut endpoints, &op), Ok(true));
        assert_eq!(
            endpoints,
            vec![json!({
                "id": "e1", "name": "Hook", "enabled": true, "events": ["task.completed"],
                "url": "https://hook.example/private-path", "signSecret": "sign-secret",
                "headers": { "Authorization": "Bearer secret-token" }
            })]
        );

        // 关闭共享时清除云端副本:三项凭据移除并重新记入 `needs`。
        let mut wire = member.shared;
        assert!(Webhooks.remove_credentials(&mut wire, false));
        assert_eq!(wire["needs"], json!(["headers", "sign_secret", "url"]));
        assert!(wire.get("url").is_none() && wire.get("headers").is_none());
    }

    #[test]
    fn an_update_applies_shared_credentials_but_empty_ones_keep_the_local_values() {
        let mut endpoints = vec![json!({
            "id": "e1", "name": "Hook", "url": "https://hook.example/old",
            "headers": { "Authorization": "Bearer mine" }, "signSecret": "mine"
        })];
        let op = Op::Upsert {
            key: "webhooks.endpoints.test".to_owned(),
            id: "e1".to_owned(),
            wire: object(json!({
                "v": 1, "id": "e1", "name": "Hook", "url": "https://hook.example/new",
                "headers": {}, "sign_secret": "", "needs": []
            })),
            existing: true,
            credentials: Map::new(),
        };
        assert_eq!(mutate(&mut endpoints, &op), Ok(true));
        assert_eq!(
            endpoints[0],
            json!({
                "id": "e1", "name": "Hook", "url": "https://hook.example/new",
                "headers": { "Authorization": "Bearer mine" }, "signSecret": "mine"
            })
        );
    }
}
