//! 按域名学习连接上限：读取、记录与落库。

use crate::conn_policy::ConnPolicyEntry;
use crate::conn_policy::conn_cap_cache;
use crate::conn_policy::conn_cap_fresh;
use crate::conn_policy::extract_host;
use crate::conn_policy::now_unix_secs;
use crate::conn_policy::prune_stale_faces;
use crate::conn_policy::read_conn_policy;
use crate::db::Db;
use crate::logger::log_info;
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// 域名连接策略缓存（负面上限 + 正面起步提示）
// ---------------------------------------------------------------------------
// 负面面（cap）：当 coordinator 检测到某域名的服务器拒绝多连接（403/429、
// 惩罚性崩塌回滚），把【削减后的连接上限】记入进程级缓存（1 = 单连接）。
// 后续对同域名的下载任务以该值裁剪 worker 上限，避免重蹈覆辙；重复记录取
// 更低值（更保守的观察优先）。
// 正面面（hint）：任务【无任何拒绝信号】成功完成时，把实际维持过的连接
// 规模记入缓存；同域名后续任务以 min(hint, worker_cap) 作为 ramp 起步额度，
// 消除对已证明主机的重复爬坡（2→4→8→…，每次翻倍一个评估窗）。hint 只是
// 起点：ramp 评估/冻结/崩塌回滚照常生效，读取时被未过期 cap 钳制（负面
// 观察恒压制正面提示）。
// 两面各自持时间戳，独立走 24h TTL——服务器策略可能变化，过期后重新学习。
//
// 持久化：缓存经 config 表（key = `domain_conn_caps`）跨重启保留——
// Engine 启动时 [`load_domain_conn_caps`] 读回，记录点经
// [`record_domain_conn_cap_persist`] / [`record_domain_conn_hint_persist`]
// 异步落盘。时间戳用 Unix 秒（墙钟），使 TTL 判定跨进程生命周期依然成立。

/// 持久化缓存的 config 表 key。
pub(super) const CONN_CAP_CONFIG_KEY: &str = "domain_conn_caps";

/// 记录某域名学习到的连接上限（1 = 单连接）。与【未过期】的既有记录取更低值
/// 并刷新 TTL；已过期的旧值不参与合并（读取侧视其为不存在，写入侧同样以本次
/// 新鲜观察直接覆盖，两侧语义一致）。仅更新内存；持久化用
/// [`record_domain_conn_cap_persist`]。
pub(crate) fn record_domain_conn_cap(url: &str, cap: i32) {
    let cap = cap.max(1);
    if let Some(host) = extract_host(url)
        && let Ok(mut cache) = conn_cap_cache().lock()
    {
        let now = now_unix_secs();
        let entry = cache.entry(host.clone()).or_default();
        let effective = if entry.cap > 0 && conn_cap_fresh(entry.cap_ts, now) {
            entry.cap.min(cap)
        } else {
            cap
        };
        entry.cap = effective;
        entry.cap_ts = now;
        log_info!(
            "[conn-policy] 记录域名 {} 连接上限 {}，24h 内新任务按此上限调度",
            host,
            effective
        );
    }
}

/// 记录连接上限并异步落盘（记录点常规入口——拒绝事件本就低频，逐次落盘）。
pub(crate) fn record_domain_conn_cap_persist(url: &str, cap: i32, db: &Db) {
    record_domain_conn_cap(url, cap);
    persist_domain_conn_caps(db);
}

/// 记录某域名的正面起步提示：一次【无拒绝】完成的任务实际维持过的连接
/// 规模。与【未过期】的既有 hint 取更高值（更大的已证明容量优先）并刷新
/// TTL；已过期的旧值以本次新鲜观察直接覆盖。仅更新内存；持久化用
/// [`record_domain_conn_hint_persist`]。
pub(crate) fn record_domain_conn_hint(url: &str, scale: i32) {
    let scale = scale.max(1);
    if let Some(host) = extract_host(url)
        && let Ok(mut cache) = conn_cap_cache().lock()
    {
        let now = now_unix_secs();
        let entry = cache.entry(host.clone()).or_default();
        let effective = if entry.hint > 0 && conn_cap_fresh(entry.hint_ts, now) {
            entry.hint.max(scale)
        } else {
            scale
        };
        entry.hint = effective;
        entry.hint_ts = now;
        log_info!(
            "[conn-policy] 记录域名 {} 起步提示 {}（无拒绝完成的实测规模），24h 内同域名任务按此起步",
            host,
            effective
        );
    }
}

/// 记录正面起步提示并异步落盘（每任务成功完成至多一次，低频）。
pub(crate) fn record_domain_conn_hint_persist(url: &str, scale: i32, db: &Db) {
    record_domain_conn_hint(url, scale);
    persist_domain_conn_caps(db);
}

/// 查询某域名的 ramp 起步提示（正面学习）。未记录/已过期 → None；存在
/// 未过期负面 cap 时钳制到 cap（负面观察恒压制正面提示）。
pub(crate) fn domain_conn_hint(url: &str) -> Option<i32> {
    read_conn_policy(url)
        .and_then(|e| (e.hint > 0).then_some(if e.cap > 0 { e.hint.min(e.cap) } else { e.hint }))
}

/// 持久化格式版本。语义规则变化（字段含义、TTL 判定、合并策略）时递增——
/// 旧版本数据在加载时整体丢弃并重新学习，绝不跨版本猜测字段含义。
/// 与 aria2 `server-stat-timeout` 的思路一致：学习数据是可再生的性能缓存，
/// 失效的正确处置是丢弃重学，而非迁移。
pub(super) const CONN_CAP_FORMAT_VERSION: &str = "v3";

/// 序列化缓存为 config 存储格式：首行版本标记，之后每行
/// `host<TAB>cap<TAB>cap_ts<TAB>hint<TAB>hint_ts`（0 = 该观察面无记录）。
/// host 不可能含 TAB/换行（URL host 语法排除空白），无需转义。
pub(super) fn serialize_conn_caps(map: &HashMap<String, ConnPolicyEntry>) -> String {
    let mut lines: Vec<String> = map
        .iter()
        .map(|(host, e)| format!("{host}\t{}\t{}\t{}\t{}", e.cap, e.cap_ts, e.hint, e.hint_ts))
        .collect();
    lines.sort(); // 确定性输出，便于测试与 diff
    let mut out = String::from(CONN_CAP_FORMAT_VERSION);
    for line in lines {
        out.push('\n');
        out.push_str(&line);
    }
    out
}

/// 解析 config 存储格式。版本标记不匹配（含旧版 v1）→ 返回空表（整体
/// 重学）；版本内的畸形行静默跳过（防御手改/半写入）。
pub(super) fn parse_conn_caps(raw: &str) -> HashMap<String, ConnPolicyEntry> {
    let mut map = HashMap::new();
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some(CONN_CAP_FORMAT_VERSION) {
        return map;
    }
    for line in lines {
        let mut parts = line.split('\t');
        let (Some(host), Some(cap), Some(cap_ts), Some(hint), Some(hint_ts)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let (Ok(cap), Ok(cap_ts), Ok(hint), Ok(hint_ts)) = (
            cap.parse::<i32>(),
            cap_ts.parse::<u64>(),
            hint.parse::<i32>(),
            hint_ts.parse::<u64>(),
        ) else {
            continue;
        };
        // 每面 0 = 无记录；负值或两面皆空为非法行
        if host.is_empty() || cap < 0 || hint < 0 || (cap == 0 && hint == 0) {
            continue;
        }
        map.insert(
            host.to_string(),
            ConnPolicyEntry {
                cap,
                cap_ts,
                hint,
                hint_ts,
            },
        );
    }
    map
}

/// 统计持久化域名连接策略文本中未过期的条目数（设置页「已学习的服务器
/// 策略」计数；宿主不得复制存储格式）。版本不匹配 / 空串 → 0。
#[must_use]
pub fn count_domain_conn_policies(raw: &str) -> usize {
    let now = now_unix_secs();
    parse_conn_caps(raw)
        .into_values()
        .filter(|entry| {
            let mut entry = *entry;
            !prune_stale_faces(&mut entry, now)
        })
        .count()
}

/// Engine 启动时从 config 表读回持久化的域名连接策略（过期观察面丢弃；
/// 与内存中已有条目按面合并：cap 取更低、hint 取更高，语义分别与
/// [`record_domain_conn_cap`] / [`record_domain_conn_hint`] 一致）。
pub(crate) async fn load_domain_conn_caps(db: &Db) {
    let raw = match db.get_config(CONN_CAP_CONFIG_KEY).await {
        Ok(Some(v)) => v,
        Ok(None) => return,
        Err(e) => {
            log_info!("[conn-policy] 读取持久化域名连接策略失败（忽略）: {}", e);
            return;
        }
    };
    let now = now_unix_secs();
    let loaded = parse_conn_caps(&raw);
    if let Ok(mut cache) = conn_cap_cache().lock() {
        let mut restored = 0usize;
        for (host, mut e) in loaded {
            if prune_stale_faces(&mut e, now) {
                continue;
            }
            let entry = cache.entry(host).or_default();
            // cap 面取更低（保守优先）；内存侧无记录/已过期时直接采纳。
            if e.cap > 0
                && (entry.cap == 0 || !conn_cap_fresh(entry.cap_ts, now) || e.cap < entry.cap)
            {
                entry.cap = e.cap;
                entry.cap_ts = e.cap_ts;
            }
            // hint 面取更高（已证明容量优先）；同上直接采纳规则。
            if e.hint > 0
                && (entry.hint == 0 || !conn_cap_fresh(entry.hint_ts, now) || e.hint > entry.hint)
            {
                entry.hint = e.hint;
                entry.hint_ts = e.hint_ts;
            }
            restored += 1;
        }
        if restored > 0 {
            log_info!("[conn-policy] 已恢复 {} 条持久化域名连接策略", restored);
        }
    }
}

/// 把当前缓存快照异步写回 config 表（fire-and-forget；过期条目顺带清理）。
pub(super) fn persist_domain_conn_caps(db: &Db) {
    let snapshot = {
        let Ok(mut cache) = conn_cap_cache().lock() else {
            return;
        };
        let now = now_unix_secs();
        cache.retain(|_, e| !prune_stale_faces(e, now));
        serialize_conn_caps(&cache)
    };
    // 同步调用方（如 set_proxy_config）可能不在 runtime 内（纯单元测试），
    // 此时静默跳过——持久化是尽力而为的缓存，丢一次写不影响正确性。
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let db = db.clone();
    handle.spawn(async move {
        if let Err(e) = db.set_config(CONN_CAP_CONFIG_KEY, &snapshot).await {
            log_info!("[conn-policy] 持久化域名连接上限失败（忽略）: {}", e);
        }
    });
}

/// 清空域名连接上限缓存（内存 + 持久化）。
///
/// 网络环境变化时调用（代理配置切换）：连接上限是服务器**对某个客户端出口**
/// 的策略观察——换代理/出口 IP 后旧观察不再可信，既可能过严（新出口本可
/// 多连接）也可能过宽（新出口更受限），丢弃重学是唯一无偏的处置。
pub(crate) fn clear_domain_conn_caps(db: &Db) {
    if let Ok(mut cache) = conn_cap_cache().lock() {
        if cache.is_empty() {
            return;
        }
        log_info!(
            "[conn-policy] 网络环境变化，清空 {} 条域名连接上限观察",
            cache.len()
        );
        cache.clear();
    }
    persist_domain_conn_caps(db);
}
