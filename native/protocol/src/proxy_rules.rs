//! 站点代理规则（daemon 配置键 `proxy_rules`）的客户端侧 wire 模型。
//!
//! 值是 JSON 数组，数组顺序即优先级。解析宽松：空串 / 非法 JSON / 非数组 → 空列表，
//! 非对象元素跳过，字段缺失或类型错误回退默认值。与引擎 `fluxdown_engine::proxy_config::rules`、
//! Web `web/src/lib/proxyRules.ts`、Android `ProxyRules.kt`、iOS `ProxyRules.swift`
//! 的宽松解析逐条一致。匹配只在引擎实现，客户端经 `daemon.config.proxyRoute` 询问。

use serde::Serialize;
use serde_json::Value;

/// daemon 配置键。
pub const PROXY_RULES_KEY: &str = "proxy_rules";

/// 一条站点代理规则；编码器总是写出全部 7 个字段。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyRuleSpec {
    pub id: String,
    pub enabled: bool,
    pub name: String,
    /// `domain` / `regex`。
    #[serde(rename = "match")]
    pub match_kind: String,
    pub pattern: String,
    /// `direct` / `system` / `manual` / `custom`。
    pub action: String,
    /// 仅 `custom` 使用的代理 URL。
    pub proxy: String,
}

/// 新规则：启用、按域名匹配、直连。
pub fn new_proxy_rule(id: String) -> ProxyRuleSpec {
    ProxyRuleSpec {
        id,
        enabled: true,
        name: String::new(),
        match_kind: "domain".to_string(),
        pattern: String::new(),
        action: "direct".to_string(),
        proxy: String::new(),
    }
}

fn str_field(obj: &serde_json::Map<String, Value>, key: &str) -> String {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default()
}

fn enum_field(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    allowed: &[&str],
    fallback: &str,
) -> String {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|v| allowed.contains(v))
        .unwrap_or(fallback)
        .to_string()
}

/// 宽松解析；非对象元素跳过。
pub fn parse_proxy_rules(raw: &str) -> Vec<ProxyRuleSpec> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            Some(ProxyRuleSpec {
                id: str_field(obj, "id"),
                enabled: obj.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                name: str_field(obj, "name"),
                match_kind: enum_field(obj, "match", &["domain", "regex"], "domain"),
                pattern: str_field(obj, "pattern"),
                action: enum_field(
                    obj,
                    "action",
                    &["direct", "system", "manual", "custom"],
                    "direct",
                ),
                proxy: str_field(obj, "proxy"),
            })
        })
        .collect()
}

/// 编码为配置值。
pub fn encode_proxy_rules(rules: &[ProxyRuleSpec]) -> Result<String, serde_json::Error> {
    serde_json::to_string(rules)
}

/// 启用规则条数（状态栏 / 模式段提示）。
pub fn enabled_proxy_rule_count(raw: &str) -> usize {
    parse_proxy_rules(raw).iter().filter(|r| r.enabled).count()
}

/// 展示用代理端点：去掉凭据与末尾 `/`，如 `socks5://u:p@h:1/` → `socks5://h:1`。
pub fn proxy_display_endpoint(url: &str) -> String {
    let url = url.trim();
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None => (None, url),
    };
    let host = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let host = host.trim_end_matches('/');
    match scheme {
        Some(scheme) => format!("{scheme}://{host}"),
        None => host.to_string(),
    }
}

/// 站点代理规则的同步键（同步目录键，daemon 存储键为 [`PROXY_RULES_KEY`]）。
pub const PROXY_RULES_SYNC_KEY: &str = "proxy.rules";

/// 拆出代理地址的 userinfo：返回 `(去掉 userinfo 的地址, userinfo)`；没有 userinfo 时为 `None`。
///
/// 与引擎 `check_proxy_url` 同口径：按整段的最后一个 `@` 切分（密码里可含未编码的 `/` `?` `#`），
/// 引擎不接受主机后带路径，所以 `@` 之后就是 `host:port`。
fn split_userinfo(proxy: &str) -> Option<(String, &str)> {
    let (scheme, rest) = proxy.split_once("://")?;
    let (userinfo, host) = rest.rsplit_once('@')?;
    Some((format!("{scheme}://{host}"), userinfo))
}

/// 规则的 `id` 与 `proxy` 字段。
fn rule_id_and_proxy(rule: &Value) -> Option<(&str, &str)> {
    let object = rule.as_object()?;
    Some((object.get("id")?.as_str()?, object.get("proxy")?.as_str()?))
}

/// 本机规则值 → 同步线上值：剥离每条规则 `proxy` 地址里的账号密码，其余字段原样透传。
///
/// 空串原样返回；不是 JSON 数组时报错（无法判定是否含凭据，不上云）。
///
/// ```
/// use fluxdown_protocol::proxy_rules::proxy_rules_to_wire;
/// let wire = proxy_rules_to_wire(r#"[{"id":"a","proxy":"socks5://u:p@h:1080"}]"#).unwrap();
/// assert_eq!(wire, r#"[{"id":"a","proxy":"socks5://h:1080"}]"#);
/// ```
pub fn proxy_rules_to_wire(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    let Value::Array(mut rules) =
        serde_json::from_str::<Value>(raw).map_err(|error| error.to_string())?
    else {
        return Err("proxy rules must be a JSON array".to_owned());
    };
    for rule in &mut rules {
        let Some(proxy) = rule.get_mut("proxy") else {
            continue;
        };
        if let Some((stripped, _)) = proxy.as_str().and_then(split_userinfo) {
            *proxy = Value::String(stripped);
        }
    }
    serde_json::to_string(&rules).map_err(|error| error.to_string())
}

/// 云端线上值合并进本机：本机同 `id` 规则的地址去掉账号密码后与云端地址相同时，回填其账号密码。
///
/// 云端值不是 JSON 数组时报错；本机值无法解析时视为没有可回填的账号密码。
///
/// ```
/// use fluxdown_protocol::proxy_rules::merge_proxy_rules_from_wire;
/// let merged = merge_proxy_rules_from_wire(
///     r#"[{"id":"a","proxy":"socks5://h:1080"}]"#,
///     r#"[{"id":"a","proxy":"socks5://u:p@h:1080"}]"#,
/// )
/// .unwrap();
/// assert_eq!(merged, r#"[{"id":"a","proxy":"socks5://u:p@h:1080"}]"#);
/// ```
pub fn merge_proxy_rules_from_wire(remote: &str, local: &str) -> Result<String, String> {
    if remote.trim().is_empty() {
        return Ok(String::new());
    }
    let Value::Array(mut rules) =
        serde_json::from_str::<Value>(remote).map_err(|error| error.to_string())?
    else {
        return Err("proxy rules must be a JSON array".to_owned());
    };
    let local_rules = match serde_json::from_str::<Value>(local) {
        Ok(Value::Array(rules)) => rules,
        _ => Vec::new(),
    };
    for rule in &mut rules {
        let Some((id, proxy)) = rule_id_and_proxy(rule) else {
            continue;
        };
        if split_userinfo(proxy).is_some() {
            continue;
        }
        let restored = local_rules.iter().find_map(|local_rule| {
            let (local_id, local_proxy) = rule_id_and_proxy(local_rule)?;
            let (stripped, _) = split_userinfo(local_proxy)?;
            (local_id == id && stripped == proxy).then(|| local_proxy.to_owned())
        });
        if let (Some(restored), Some(object)) = (restored, rule.as_object_mut()) {
            object.insert("proxy".to_owned(), Value::String(restored));
        }
    }
    serde_json::to_string(&rules).map_err(|error| error.to_string())
}

/// 单个代理 / 镜像地址 → 同步线上值：剥离 userinfo（账号密码不上云），无 userinfo 时原样返回。
///
/// ```
/// use fluxdown_protocol::proxy_rules::url_to_wire;
/// assert_eq!(url_to_wire("socks5://u:p@h:1080"), "socks5://h:1080");
/// assert_eq!(url_to_wire("http://h:8080"), "http://h:8080");
/// ```
#[must_use]
pub fn url_to_wire(raw: &str) -> String {
    split_userinfo(raw).map_or_else(|| raw.to_owned(), |(stripped, _)| stripped)
}

/// 云端单地址合并进本机：本机地址去掉 userinfo 后与云端相同时，保留本机（带账号密码）的值。
///
/// ```
/// use fluxdown_protocol::proxy_rules::merge_url_from_wire;
/// assert_eq!(merge_url_from_wire("socks5://h:1", "socks5://u:p@h:1"), "socks5://u:p@h:1");
/// assert_eq!(merge_url_from_wire("socks5://g:1", "socks5://u:p@h:1"), "socks5://g:1");
/// ```
#[must_use]
pub fn merge_url_from_wire(remote: &str, local: &str) -> String {
    if split_userinfo(remote).is_none()
        && split_userinfo(local).is_some_and(|(stripped, _)| stripped == remote)
    {
        return local.to_owned();
    }
    remote.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_values_parse_to_empty() {
        for raw in ["", "nope", "{}", "42", "\"[]\""] {
            assert!(parse_proxy_rules(raw).is_empty(), "{raw}");
        }
    }

    #[test]
    fn lenient_defaults_and_non_objects_skipped() {
        let raw = r#"[1, {"id":"a","enabled":"yes","name":3,"match":"glob","pattern":"x.com","action":"tunnel","proxy":false}, null, {"id":"b","enabled":false,"match":"regex","action":"custom","proxy":"socks5://h:1"}]"#;
        let rules = parse_proxy_rules(raw);
        assert_eq!(rules.len(), 2);
        assert_eq!(
            rules[0],
            ProxyRuleSpec {
                id: "a".into(),
                enabled: true,
                name: String::new(),
                match_kind: "domain".into(),
                pattern: "x.com".into(),
                action: "direct".into(),
                proxy: String::new(),
            }
        );
        assert!(!rules[1].enabled);
        assert_eq!(rules[1].match_kind, "regex");
        assert_eq!(rules[1].action, "custom");
        assert_eq!(rules[1].proxy, "socks5://h:1");
        assert_eq!(rules[1].pattern, "");
        assert_eq!(rules[1].name, "");
    }

    #[test]
    fn missing_fields_take_defaults() {
        let rules = parse_proxy_rules("[{}]");
        assert_eq!(rules, vec![new_proxy_rule(String::new())]);
    }

    #[test]
    fn encode_round_trips_parsed_values() {
        let mut rule = new_proxy_rule("pr_1".into());
        rule.name = "GitHub".into();
        rule.pattern = "github.com".into();
        rule.action = "custom".into();
        rule.proxy = "socks5://u:p@127.0.0.1:7891".into();
        let encoded = encode_proxy_rules(std::slice::from_ref(&rule)).unwrap();
        let value: Value = serde_json::from_str(&encoded).unwrap();
        let obj = value[0].as_object().unwrap();
        assert_eq!(obj.len(), 7);
        assert_eq!(obj["match"], "domain");
        assert_eq!(parse_proxy_rules(&encoded), vec![rule]);
    }

    #[test]
    fn enabled_count_ignores_disabled() {
        let raw = r#"[{"id":"a"},{"id":"b","enabled":false},{"id":"c","enabled":true},7]"#;
        assert_eq!(enabled_proxy_rule_count(raw), 2);
        assert_eq!(enabled_proxy_rule_count(""), 0);
    }

    #[test]
    fn display_endpoint_strips_credentials() {
        assert_eq!(
            proxy_display_endpoint("socks5://user:p@ss@127.0.0.1:7891/"),
            "socks5://127.0.0.1:7891"
        );
        assert_eq!(
            proxy_display_endpoint("http://h.example:8080"),
            "http://h.example:8080"
        );
        assert_eq!(proxy_display_endpoint("u@h:1"), "h:1");
    }

    #[test]
    fn sync_wire_strips_userinfo_and_keeps_other_fields() {
        let local = r#"[{"id":"a","name":"A","action":"custom","proxy":"http://user:p%40ss@proxy.lan:8080/x"},{"id":"b","action":"direct"}]"#;
        let wire = proxy_rules_to_wire(local).unwrap();
        assert!(!wire.contains("user"));
        assert!(wire.contains(r#""proxy":"http://proxy.lan:8080/x""#));
        assert!(wire.contains(r#""id":"b""#));
        assert!(proxy_rules_to_wire("not json").is_err());
        assert_eq!(proxy_rules_to_wire(" ").unwrap(), "");
    }

    #[test]
    fn sync_wire_strips_userinfo_whose_password_has_raw_delimiters() {
        // 引擎按最后一个 `@` 切分，接受密码里未编码的 `/`、`?`、`#`；这类账号密码同样不能上云。
        let local = r#"[{"id":"a","action":"custom","proxy":"socks5://u:pa/ss?#x@h:1080"}]"#;
        let wire = proxy_rules_to_wire(local).unwrap();
        assert!(!wire.contains("pa/ss"));
        assert!(wire.contains(r#""proxy":"socks5://h:1080""#));
        let merged = merge_proxy_rules_from_wire(&wire, local).unwrap();
        assert!(merged.contains("socks5://u:pa/ss?#x@h:1080"));
    }

    #[test]
    fn sync_merge_restores_userinfo_only_for_same_id_and_endpoint() {
        let local = r#"[{"id":"a","proxy":"socks5://u:p@h:1080"},{"id":"b","proxy":"socks5://u2:p2@h:1080"}]"#;
        let remote = r#"[{"id":"a","proxy":"socks5://h:1080"},{"id":"b","proxy":"socks5://other:1080"},{"id":"c","proxy":"socks5://h:1080"}]"#;
        let merged: Value =
            serde_json::from_str(&merge_proxy_rules_from_wire(remote, local).unwrap()).unwrap();
        assert_eq!(merged[0]["proxy"], "socks5://u:p@h:1080");
        assert_eq!(
            merged[1]["proxy"], "socks5://other:1080",
            "endpoint changed"
        );
        assert_eq!(
            merged[2]["proxy"], "socks5://h:1080",
            "no local rule with id c"
        );
        let kept =
            merge_proxy_rules_from_wire(r#"[{"id":"a","proxy":"socks5://x:y@h:1"}]"#, "").unwrap();
        assert!(kept.contains("x:y@h"));
    }
}
