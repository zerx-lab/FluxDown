//! 同步目录归属与线上值形态:键的 owner、本机值 ↔ 线上值转换、云端条目解析。

use std::collections::BTreeMap;

use serde_json::Value;

use fluxdown_protocol::proxy_rules::{PROXY_RULES_SYNC_KEY, proxy_rules_to_wire, url_to_wire};
use fluxdown_protocol::{setting_spec, validate_value};

use super::{SyncItem, SyncOwner};
use crate::state::PersistedSyncEntry;

/// 自定义分类的同步键；线上值剥离各设备不同的 `saveDir`。
pub(super) const CUSTOM_CATEGORIES_KEY: &str = "custom_categories";

/// 本机值可能带代理账号密码(userinfo)的单地址键:线上值剥离 userinfo,云端值应用时回填本机同端点的
/// 账号密码(同站点代理规则);变更记录不留这些键的旧值。
pub(super) const CREDENTIAL_URL_KEYS: [&str; 7] = [
    "proxy.protocol_http",
    "proxy.protocol_ftp",
    "proxy.protocol_hls",
    "proxy.protocol_dash",
    "proxy.protocol_bt",
    "proxy.protocol_ed2k",
    "general.component_mirror_base",
];

/// 本机值带账号密码、不得进入变更记录的键(站点代理规则 + 单地址代理 / 镜像键)。
pub(super) fn carries_local_credentials(key: &str) -> bool {
    key == PROXY_RULES_SYNC_KEY || CREDENTIAL_URL_KEYS.contains(&key)
}

/// 键的同步归属；目录外的键一律 `Excluded`（设备本地，不上云、不应用）。
#[must_use]
pub fn owner_for_key(key: &str) -> SyncOwner {
    setting_spec(key).map_or(SyncOwner::Excluded, |spec| spec.owner)
}

/// 解析云端条目（拉取项 / 推送冲突项）：坏条目只记录并跳过。
pub(super) fn parse_items(values: Vec<Value>) -> Vec<SyncItem> {
    values
        .into_iter()
        .filter_map(
            |value| match serde_json::from_value::<SyncItem>(value.clone()) {
                Ok(item) => Some(item),
                Err(error) => {
                    tracing::warn!(error = %error, item = %value, "skipping malformed sync item");
                    None
                }
            },
        )
        .collect()
}

/// 推送线上形态：`baseVersion` 是本机编辑所基于的云端版本（脏键拉取期间不上浮），
/// `editedAt` 是本机编辑时刻（毫秒）；没有真实编辑时刻（播种）时省略，由云端取当前时间。
pub(super) fn push_item(key: &str, entry: &PersistedSyncEntry) -> Value {
    let mut item = serde_json::Map::new();
    item.insert("key".to_owned(), Value::from(key));
    item.insert("value".to_owned(), entry.value.clone());
    item.insert("deleted".to_owned(), Value::from(entry.deleted));
    item.insert("baseVersion".to_owned(), Value::from(entry.version));
    if let Some(edited_at) = entry.edited_at_ms {
        item.insert("editedAt".to_owned(), Value::from(edited_at));
    }
    Value::Object(item)
}

/// 条目的线上值超过云端单值上限(64 KB):不推送,范围页标「超出大小上限」。
pub(super) fn entry_too_large(entry: &PersistedSyncEntry) -> bool {
    !entry.deleted
        && serde_json::to_vec(&entry.value).map_or(true, |bytes| {
            bytes.len() > fluxdown_protocol::MAX_SYNC_VALUE_BYTES
        })
}

pub(super) fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// 本机值 → 线上值：校验后剥离设备 / 凭据字段（分类的 `saveDir`、代理规则 / 代理地址 / 组件镜像地址里的账号密码）。
pub(super) fn to_sync_wire(key: &str, value: Value) -> Result<Value, String> {
    if key == CUSTOM_CATEGORIES_KEY {
        return categories_to_wire(&value);
    }
    validate_value(key, &value)?;
    if key == PROXY_RULES_SYNC_KEY {
        let raw = value.as_str().ok_or("proxy rules must be a string")?;
        return proxy_rules_to_wire(raw).map(Value::String);
    }
    if CREDENTIAL_URL_KEYS.contains(&key) {
        let raw = value.as_str().ok_or("proxy url must be a string")?;
        return Ok(Value::String(url_to_wire(raw)));
    }
    Ok(value)
}

/// 自定义分类线上形态：分类对象数组，剥离各设备目录不同的 `saveDir`。
pub(super) fn categories_to_wire(value: &Value) -> Result<Value, String> {
    let mut list = parse_category_list(value)?;
    for category in &mut list {
        if let Some(object) = category.as_object_mut() {
            object.remove("saveDir");
        }
    }
    Ok(Value::Array(list))
}

/// 云端分类合并进本机：保留本机同 id 分类的 `saveDir`；本机偏好的存储形态（JSON 字符串 / 数组）不变。
pub(super) fn merge_categories_from_wire(
    remote: &Value,
    local: Option<&Value>,
) -> Result<Value, String> {
    let mut list = parse_category_list(remote)?;
    let local_categories = match local.map(parse_category_list).transpose() {
        Ok(categories) => categories.unwrap_or_default(),
        Err(reason) => {
            // 旧的本机值不可解析时仍可恢复云端分类；无法保留的本机目录必须可诊断。
            tracing::warn!(reason = %reason, "cannot preserve local category directories while merging cloud categories");
            Vec::new()
        }
    };
    let local_dirs = local_categories
        .into_iter()
        .filter_map(|category| {
            let id = category.get("id")?.as_str()?.to_owned();
            let dir = category.get("saveDir")?.as_str()?.to_owned();
            (!dir.is_empty()).then_some((id, dir))
        })
        .collect::<BTreeMap<_, _>>();
    for category in &mut list {
        let Some(object) = category.as_object_mut() else {
            continue;
        };
        object.remove("saveDir");
        if let Some(dir) = object
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| local_dirs.get(id))
        {
            object.insert("saveDir".to_owned(), Value::String(dir.clone()));
        }
    }
    let merged = Value::Array(list);
    if matches!(local, Some(Value::String(_))) {
        serde_json::to_string(&merged)
            .map(Value::String)
            .map_err(|error| error.to_string())
    } else {
        Ok(merged)
    }
}

fn parse_category_list(value: &Value) -> Result<Vec<Value>, String> {
    match value {
        Value::Array(list) => Ok(list.clone()),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(list)) => Ok(list),
            Ok(_) => Err("custom_categories must be a JSON array".to_owned()),
            Err(error) => Err(format!("custom_categories is not valid JSON: {error}")),
        },
        _ => Err("custom_categories must be an array".to_owned()),
    }
}
