//! 云同步集合（RSS 订阅、Webhook 端点、插件安装、插件配置）的键名与纯规则。
//!
//! 每个集合成员是独立同步键 `<范围键>.<成员段>`，成员段 = 成员 id 的 SHA-256 前 24 位十六进制
//! （成员 id 如插件 identity `author@name` 含 `@` / `-`，不满足云端键名规则）。值里带原 id，
//! 值里的 id 与键不符时按毒值跳过。线上形态与字段分类见 `docs/cloud-sync-v2-design.md` §2.5。

use crate::digest::{sha256, to_hex};

/// RSS 订阅集合范围键。
pub const RSS_SOURCES_SCOPE: &str = "rss.sources";
/// Webhook 端点集合范围键。
pub const WEBHOOK_ENDPOINTS_SCOPE: &str = "webhooks.endpoints";
/// 插件安装 + 启用集合范围键。
pub const PLUGINS_SCOPE: &str = "plugins.installed";
/// 插件配置集合范围键（与安装分开开关；卸载不删云端配置）。
pub const PLUGIN_SETTINGS_SCOPE: &str = "plugins.settings";

/// 全部集合范围键。
pub const COLLECTION_SCOPES: &[&str] = &[
    RSS_SOURCES_SCOPE,
    WEBHOOK_ENDPOINTS_SCOPE,
    PLUGINS_SCOPE,
    PLUGIN_SETTINGS_SCOPE,
];

/// 成员键段长度（十六进制字符数）。
const MEMBER_SEGMENT_LEN: usize = 24;

/// 集合成员 id → 同步键。
///
/// ```
/// use fluxdown_protocol::sync_collections::{member_key, PLUGINS_SCOPE};
/// let key = member_key(PLUGINS_SCOPE, "alice@bili");
/// assert!(key.starts_with("plugins.installed."));
/// assert_eq!(key.len(), "plugins.installed.".len() + 24);
/// ```
#[must_use]
pub fn member_key(scope: &str, id: &str) -> String {
    let hex = to_hex(&sha256(id.as_bytes()));
    let segment = hex.get(..MEMBER_SEGMENT_LEN).unwrap_or(&hex);
    format!("{scope}.{segment}")
}

/// 同步键所属的集合范围键；不是集合成员键时为 `None`。
#[must_use]
pub fn collection_scope_of(key: &str) -> Option<&'static str> {
    COLLECTION_SCOPES.iter().copied().find(|scope| {
        key.strip_prefix(scope)
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|segment| {
                segment.len() == MEMBER_SEGMENT_LEN
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
    })
}

/// 成员值里的 id 与键一致（防止把一个成员的值写到另一个成员键下）。
#[must_use]
pub fn member_id_matches(key: &str, id: &str) -> bool {
    collection_scope_of(key).is_some_and(|scope| member_key(scope, id) == key)
}

/// 订阅 / 端点地址可能携带凭据（passkey、token、签名等）：判定为真时地址不上云，新设备补填。
///
/// 满足任一即判定：有 userinfo；查询参数名按 `_` `-` `.` 拆开后有一段是凭据词，或以 `key` /
/// `token` / `secret` / `pass` 结尾（`keyword`、`author`、`guid` 不算）；查询值或路径段是 ≥ 16 位
/// 十六进制串或 ≥ 28 位字母数字混合串（24 位的 YouTube 频道 id 不算）。误判方向安全（目标端补填一次）。
///
/// ```
/// use fluxdown_protocol::sync_collections::url_may_carry_credentials;
/// assert!(url_may_carry_credentials("https://pt.example/rss?passkey=abc"));
/// assert!(!url_may_carry_credentials("https://example.com/feed.xml"));
/// ```
#[must_use]
pub fn url_may_carry_credentials(url: &str) -> bool {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (before_fragment, _) = rest.split_once('#').unwrap_or((rest, ""));
    let (path_part, query) = before_fragment
        .split_once('?')
        .unwrap_or((before_fragment, ""));
    let authority_end = path_part.find('/').unwrap_or(path_part.len());
    let authority = path_part.get(..authority_end).unwrap_or_default();
    if authority.contains('@') {
        return true;
    }
    let path = path_part.get(authority_end..).unwrap_or_default();
    if path
        .split(['/', '.'])
        .any(|segment| looks_like_secret(segment.trim_end_matches('=')))
    {
        return true;
    }
    query.split('&').any(|pair| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        credential_param(name) || looks_like_secret(value.trim_end_matches('='))
    })
}

/// 查询参数名是否像凭据：拆段后整段命中凭据词，或整名以凭据后缀结尾（`rsskey`、`authkey`、
/// `access_token`、`torrent_pass`）。只含凭据词子串的普通参数（`keyword`、`author`、`guid`）不算。
fn credential_param(name: &str) -> bool {
    const WORDS: &[&str] = &[
        "passkey",
        "token",
        "key",
        "auth",
        "sign",
        "signature",
        "secret",
        "uid",
        "pass",
        "password",
        "sid",
        "session",
        "sessionid",
        "apikey",
        "authkey",
    ];
    const SUFFIXES: &[&str] = &["key", "token", "secret", "pass"];
    let name = name.to_ascii_lowercase();
    name.split(['_', '-', '.'])
        .any(|segment| WORDS.contains(&segment))
        || SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

/// ≥ 16 位十六进制串，或 ≥ 28 位同时含字母和数字的串（允许 `-` `_` 分隔，覆盖 UUID / base64url / JWT
/// 片段；常见的 24 位公开 id 如 YouTube 频道 id 不算）。
fn looks_like_secret(text: &str) -> bool {
    let all_hex = text.bytes().all(|byte| byte.is_ascii_hexdigit());
    if text.len() >= 16 && all_hex {
        return true;
    }
    let compact = text.bytes().filter(|byte| *byte != b'-' && *byte != b'_');
    text.len() >= 28
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        && compact.clone().any(|byte| byte.is_ascii_digit())
        && compact.clone().any(|byte| byte.is_ascii_alphabetic())
        && !text.contains("--")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_keys_round_trip_to_their_scope_and_bind_the_id() {
        for scope in COLLECTION_SCOPES {
            let key = member_key(scope, "alice@bili-x");
            assert_eq!(collection_scope_of(&key), Some(*scope));
            assert!(member_id_matches(&key, "alice@bili-x"));
            assert!(!member_id_matches(&key, "mallory@bili"));
        }
        assert_eq!(collection_scope_of("rss.sources"), None);
        assert_eq!(collection_scope_of("rss.sources.xyz"), None);
        assert_eq!(collection_scope_of("download.default_segments"), None);
    }

    #[test]
    fn credential_heuristics_flag_tokens_and_userinfo_only() {
        for url in [
            "https://u:p@feed.example/rss",
            "https://pt.example/torrentrss.php?rows=10&linktype=dl&passkey=x",
            "https://pt.example/rss/0123456789abcdef0123/feed",
            "https://example.com/rss?x=a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5",
            "https://example.com/rss?Token=1",
            "https://rss.plex.tv/550e8400-e29b-41d4-a716-446655440000",
            "https://example.com/rss?t=eyJhbGciOiJIUzI1NiJ9_abc-123xyz",
            "https://pt.example/0123456789abcdef0123.xml",
            "https://pt.example/rss.php?rsskey=x",
            "https://pt.example/rss.php?torrent_pass=x",
            "https://api.example/feed?access_token=x",
            "https://mikanani.me/RSS/MyBangumi?token=x",
        ] {
            assert!(url_may_carry_credentials(url), "{url}");
        }
        for url in [
            "https://example.com/feed.xml",
            "https://nyaa.si/?page=rss&q=one+piece&c=1_2",
            "https://example.com/rss?category=movies&page=2",
            "https://www.youtube.com/feeds/videos.xml?channel_id=UCsBjURrPoezykLs9EqgamOA",
            "https://rsshub.app/youtube/channel/UCsBjURrPoezykLs9EqgamOA",
            "https://share.dmhy.org/topics/rss/rss.xml?keyword=%E8%91%AC%E9%80%81",
            "https://example.com/rss?author=alice&guid=42",
            "",
        ] {
            assert!(!url_may_carry_credentials(url), "{url}");
        }
    }
}
