//! 众包遥测采样缓冲（P2 客户端侧）。
//!
//! 引擎在两个观测点采样：connect 预筛（连接耗时/死活）与 worker 段完成
//! 回报（吞吐/失败）。样本进入进程级有界环形缓冲，去抖持久化到 config 表
//! `cdn_pending_reports`（JSON 数组）；**上传由 agent `cdn_worker` 负责**（引擎不
//! 持有云端会话）：agent 周期（30min + 下载完成后延迟）读取该 key → `POST /api/v1/cdn/report` →
//! 成功后写空值清空（宿主 apply-config 分支转调 [`clear`]）。
//!
//! 隐私边界（方案 §5.3 + 2026-11-30 CDN 加速网络口径）：只采
//! `(host, ip, connect_ms, throughput_bps, ok, origin, role)`——无 URL path/query/token/
//! 本机信息；`origin` 只是 IP 的解析来源标签（`sys` / `doh:<端点>`），`role` 只是样本
//! 所在的下载路径（直连 / 聚合节点 / 云端推荐节点，见 [`SampleRole`]）；`device_hash`
//! 由服务端从鉴权设备派生（客户端不发送）。采样受 config `cdn_crowd_enabled`
//! 门控（[`super::crowd_enabled`]），关闭时不采样、不出租约并清空待上传数据。
//!
//! 可靠性取舍：遥测是尽力而为——「agent 读取与清空之间新增的样本」会丢
//! （不会重复），缓冲溢出丢最旧样本。任何失败都不影响下载功能。

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex as StdMutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::logger::log_info;

/// config 表 key：待上传样本（agent 上报成功后写空清空）。
const PENDING_KEY: &str = "cdn_pending_reports";

/// 缓冲容量：超出丢最旧。64 条 = 服务端单次批量上限；4 批的余量足够
/// 覆盖 agent 30min 上报周期内的正常样本量。
const MAX_PENDING: usize = 256;

/// 持久化去抖（秒）：样本高频（每段一条），逐条落盘无意义。
const PERSIST_MIN_GAP_SECS: u64 = 30;

/// 样本所在的下载路径。云端据此统计加速使用率、节点相对直连的提速与推荐
/// 节点贡献；不含任何用户数据。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SampleRole {
    /// 任务默认直连连接（SYS 槽位，按 hostname 路由、未钉定 IP）。
    Sys,
    /// 多节点聚合的钉定节点，IP 不在云端推荐里。
    Node,
    /// 多节点聚合的钉定节点，IP 来自云端推荐（hints）。
    Hint,
}

impl SampleRole {
    /// 钉定节点的角色：是否来自云端推荐。
    pub(crate) fn pinned(hinted: bool) -> Self {
        if hinted { Self::Hint } else { Self::Node }
    }
}

/// 单条遥测样本（与 `POST /api/v1/cdn/report` 的 `samples[]` 元素同构）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CdnSample {
    pub host: String,
    pub ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connect_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub throughput_bps: Option<u64>,
    pub ok: bool,
    /// 节点 IP 的解析来源（`sys` / `doh:<端点>`）；旧缓冲反序列化缺省为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// 样本所在的下载路径；旧缓冲反序列化缺省为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<SampleRole>,
}

static PENDING: OnceLock<StdMutex<VecDeque<CdnSample>>> = OnceLock::new();
static LAST_PERSIST_SECS: AtomicU64 = AtomicU64::new(0);

fn pending() -> &'static StdMutex<VecDeque<CdnSample>> {
    PENDING.get_or_init(|| StdMutex::new(VecDeque::new()))
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 记录一条样本。超容量丢最旧；按去抖间隔持久化。CDN 加速网络关闭时丢弃。
pub fn record(sample: CdnSample, db: &Db) {
    if !super::crowd_enabled() {
        return;
    }
    if let Ok(mut buf) = pending().lock() {
        if buf.len() >= MAX_PENDING {
            buf.pop_front();
        }
        buf.push_back(sample);
    }
    let now = now_unix_secs();
    let last = LAST_PERSIST_SECS.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= PERSIST_MIN_GAP_SECS
        && LAST_PERSIST_SECS
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        persist(db);
    }
}

/// connect 预筛观测点的便捷入口（只预筛钉定候选，`role` 为 node / hint）。
pub(crate) fn record_connect(
    host: &str,
    ip: IpAddr,
    connect_ms: u32,
    ok: bool,
    origin: &str,
    role: SampleRole,
    db: &Db,
) {
    record(
        CdnSample {
            host: host.to_string(),
            ip: ip.to_string(),
            connect_ms: Some(connect_ms),
            throughput_bps: None,
            ok,
            origin: origin_label(origin),
            role: Some(role),
        },
        db,
    );
}

/// 段完成观测点的便捷入口：钉定节点（来源 = 解析器标签）与直连 SYS 路径
/// （来源 `sys`，IP 取实际连接的对端地址）。
pub(crate) fn record_segment(
    host: &str,
    ip: IpAddr,
    throughput_bps: Option<u64>,
    ok: bool,
    origin: &str,
    role: SampleRole,
    db: &Db,
) {
    record(
        CdnSample {
            host: host.to_string(),
            ip: ip.to_string(),
            connect_ms: None,
            throughput_bps,
            ok,
            origin: origin_label(origin),
            role: Some(role),
        },
        db,
    );
}

fn origin_label(origin: &str) -> Option<String> {
    (!origin.is_empty()).then(|| origin.to_string())
}

/// agent 上报完成（宿主收到 `cdn_pending_reports` 空值写入）→ 清空缓冲。
/// 读取与清空之间新增的样本按设计丢弃（绝不重复上报）。
pub fn clear() {
    if let Ok(mut buf) = pending().lock() {
        buf.clear();
    }
    log_info!("[cdn-telemetry] 待上传样本已上报清空");
}

/// CDN 加速网络被关闭：清空内存缓冲并抹掉已持久化的待上传样本与租约。
pub(crate) fn discard(db: &Db) {
    if let Ok(mut buf) = pending().lock() {
        buf.clear();
    }
    let db = db.clone();
    tokio::spawn(async move {
        if let Err(e) = db.discard_cdn_reports().await {
            log_info!("[cdn-telemetry] 清空待上传样本失败: {:#}", e);
        }
    });
}

/// 原子取走当前全部样本；取走后新样本进入新的缓冲。
pub fn take_all() -> Vec<CdnSample> {
    match pending().lock() {
        Ok(mut buffer) => buffer.drain(..).collect(),
        Err(_) => Vec::new(),
    }
}

/// 租约持久化失败时把样本恢复到新缓冲之前，并保持容量上限。
pub fn restore_front(samples: Vec<CdnSample>) {
    if let Ok(mut buffer) = pending().lock() {
        for sample in samples.into_iter().rev() {
            buffer.push_front(sample);
        }
        while buffer.len() > MAX_PENDING {
            buffer.pop_back();
        }
    }
}

/// 启动时回读上次进程遗留的待上传样本（合并到缓冲头部）。
pub(crate) async fn load_pending(db: &Db) {
    let Ok(Some(raw)) = db.get_config(PENDING_KEY).await else {
        return;
    };
    if raw.trim().is_empty() {
        return;
    }
    let Ok(samples) = serde_json::from_str::<Vec<CdnSample>>(&raw) else {
        return;
    };
    if let Ok(mut buf) = pending().lock() {
        for s in samples.into_iter().rev() {
            if buf.len() >= MAX_PENDING {
                break;
            }
            buf.push_front(s);
        }
    }
}
/// 同步落盘当前缓冲快照（await 完成）。供宿主在 agent `cdn_worker`
/// 读取 config 前调用，保证上报读到的 `cdn_pending_reports` 含全部
/// 内存样本——否则去抖窗口尾部的样本（下载结束后不再有新 record 触发
/// persist）会一直滞留内存、随进程退出丢失。缓冲为空时不写（避免把
/// 已存在的待上传 JSON 覆盖为空数组）。
pub async fn flush(db: &Db) {
    let snapshot: Vec<CdnSample> = match pending().lock() {
        Ok(buf) => buf.iter().cloned().collect(),
        Err(_) => return,
    };
    if snapshot.is_empty() {
        return;
    }
    let Ok(json) = serde_json::to_string(&snapshot) else {
        return;
    };
    LAST_PERSIST_SECS.store(now_unix_secs(), Ordering::Relaxed);
    if let Err(e) = db.set_config(PENDING_KEY, &json).await {
        log_info!("[cdn-telemetry] flush 落盘失败（忽略）: {}", e);
    }
}

/// 把当前缓冲快照写回 config 表（fire-and-forget）。
fn persist(db: &Db) {
    let snapshot: Vec<CdnSample> = match pending().lock() {
        Ok(buf) => buf.iter().cloned().collect(),
        Err(_) => return,
    };
    let Ok(json) = serde_json::to_string(&snapshot) else {
        return;
    };
    let db = db.clone();
    tokio::spawn(async move {
        if let Err(e) = db.set_config(PENDING_KEY, &json).await {
            log_info!("[cdn-telemetry] 待上传样本持久化失败（忽略）: {}", e);
        }
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{CdnSample, MAX_PENDING, SampleRole, clear, pending};

    fn sample(n: u32) -> CdnSample {
        CdnSample {
            host: "t.example".to_string(),
            ip: format!("10.9.0.{}", n % 250),
            connect_ms: Some(n),
            throughput_bps: None,
            ok: true,
            origin: None,
            role: None,
        }
    }

    /// 直接操作缓冲（record 需要 Db；缓冲语义与开关语义分开测）。
    #[test]
    fn buffer_caps_and_clears() {
        clear();
        {
            let mut buf = pending().lock().unwrap();
            for n in 0..(MAX_PENDING as u32 + 10) {
                if buf.len() >= MAX_PENDING {
                    buf.pop_front();
                }
                buf.push_back(sample(n));
            }
            assert_eq!(buf.len(), MAX_PENDING);
            // 丢最旧：队首应是第 10 条。
            assert_eq!(buf.front().unwrap().connect_ms, Some(10));
        }
        clear();
        assert!(pending().lock().unwrap().is_empty());
    }

    #[test]
    fn sample_serde_roundtrip_omits_none() {
        let s = CdnSample {
            host: "h".into(),
            ip: "1.2.3.4".into(),
            connect_ms: None,
            throughput_bps: Some(1_000_000),
            ok: false,
            origin: None,
            role: Some(SampleRole::Hint),
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("connect_ms"), "None 字段不应出现在 JSON");
        assert!(json.contains("throughput_bps"));
        // 云端契约：role 取值为小写 `sys` / `node` / `hint`。
        assert!(json.contains(r#""role":"hint""#), "{json}");
        let back: CdnSample = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
    }
}
