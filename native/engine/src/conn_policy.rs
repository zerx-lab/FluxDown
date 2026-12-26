//! 按域名学习到的并发连接上限。

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;
use std::time::Duration;

/// TTL: 24 小时后允许重新尝试多连接。
pub(crate) const CONN_CAP_TTL: Duration = Duration::from_secs(24 * 3600);

/// 域名连接策略缓存条目——两个正交观察面，各自持时间戳独立走 TTL：
/// - `cap`（负面）：拒绝多连接后学到的连接上限。合并取更低，硬约束。
/// - `hint`（正面）：无拒绝完成任务实际维持过的规模。合并取更高，仅作
///   ramp 起步额度——读取时被未过期 cap 钳制，不构成天花板。
///
/// 0 = 该观察面无记录。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ConnPolicyEntry {
    pub(crate) cap: i32,
    pub(crate) cap_ts: u64,
    pub(crate) hint: i32,
    pub(crate) hint_ts: u64,
}

/// 进程级的域名 → 连接策略（负面上限 + 正面起步提示）缓存。
pub(crate) static DOMAIN_CONN_CAPS: OnceLock<StdMutex<HashMap<String, ConnPolicyEntry>>> =
    OnceLock::new();

pub(crate) fn conn_cap_cache() -> &'static StdMutex<HashMap<String, ConnPolicyEntry>> {
    DOMAIN_CONN_CAPS.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// 当前 Unix 秒（墙钟早于 epoch 的病态时钟回退为 0，仅影响 TTL 判定的保守性）。
pub(crate) fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 时间戳是否仍在 TTL 内。
pub(crate) fn conn_cap_fresh(recorded_secs: u64, now_secs: u64) -> bool {
    now_secs.saturating_sub(recorded_secs) < CONN_CAP_TTL.as_secs()
}

/// 就地清除条目中已过期的观察面；返回条目是否两面皆空（可整体移除）。
pub(crate) fn prune_stale_faces(entry: &mut ConnPolicyEntry, now: u64) -> bool {
    if entry.cap > 0 && !conn_cap_fresh(entry.cap_ts, now) {
        entry.cap = 0;
        entry.cap_ts = 0;
    }
    if entry.hint > 0 && !conn_cap_fresh(entry.hint_ts, now) {
        entry.hint = 0;
        entry.hint_ts = 0;
    }
    entry.cap == 0 && entry.hint == 0
}

/// 提取 URL 的 host 部分（含端口），用于域名级缓存的 key。
pub(crate) fn extract_host(url: &str) -> Option<String> {
    url::Url::parse(url).ok().and_then(|u| {
        u.host_str().map(|h| {
            if let Some(port) = u.port() {
                format!("{}:{}", h, port)
            } else {
                h.to_string()
            }
        })
    })
}

/// 查询某域名学习到的连接上限（未记录或已过期 → None）。
pub(crate) fn domain_conn_cap(url: &str) -> Option<i32> {
    read_conn_policy(url).and_then(|e| (e.cap > 0).then_some(e.cap))
}

/// 读取某域名的策略条目快照：顺带就地清除过期观察面，两面皆空时移除整条。
pub(crate) fn read_conn_policy(url: &str) -> Option<ConnPolicyEntry> {
    let host = extract_host(url)?;
    let mut cache = conn_cap_cache().lock().ok()?;
    let now = now_unix_secs();
    let entry = cache.get_mut(&host)?;
    if prune_stale_faces(entry, now) {
        cache.remove(&host);
        return None;
    }
    Some(*entry)
}
