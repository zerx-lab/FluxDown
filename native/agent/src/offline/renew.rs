//! 取回任务的下载地址续签：FluxCloud 签发的地址约 15 分钟过期，交付域名也可能故障。本机任务因此
//! 失败（daemon 状态 4）时，按失败原因换发新地址（必要时排除故障域名）→ `daemon.task.changeUrl`
//! → `daemon.task.resume`，已下载的分段保留。
//!
//! 只由任务失败事件驱动，没有周期任务（空闲静默）；每个本机任务在时间窗内的换发次数有上限，
//! 避免源头真的不可用时无限循环。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 时间窗内单个本机任务最多换发的次数。
const MAX_RENEWALS: usize = 6;
/// 换发计数的时间窗。
const RENEWAL_WINDOW: Duration = Duration::from_secs(30 * 60);

/// 本机任务失败的原因中可以靠换发地址解决的两类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    /// 地址过期 / 被拒（401 / 403 / 404 / 410）：同一交付域名换发即可。
    Expired,
    /// 交付侧故障（5xx / 408 / 429 / 连接失败）：换发时排除上一次的交付域名。
    Delivery,
}

/// 由 daemon 任务的错误文本判断能否靠换发地址恢复；本地错误（磁盘、权限等）返回 `None`。
///
/// 引擎错误没有结构化字段：HTTP 失败形如 `HTTP status client error (403 Forbidden) for url (…)`
/// 或 `HTTP 403`，网络失败带稳定的 `[net:<类别>]` 标签（`fluxdown_engine::net_failure`）。
pub(super) fn classify(error_message: &str) -> Option<Failure> {
    let lower = error_message.to_ascii_lowercase();
    if let Some(status) = http_status(&lower) {
        return match status {
            401 | 403 | 404 | 410 => Some(Failure::Expired),
            408 | 429 | 500..=599 => Some(Failure::Delivery),
            _ => None,
        };
    }
    lower.contains("[net:").then_some(Failure::Delivery)
}

/// 错误文本里的 HTTP 状态码：只看 `http` 字样后的 32 个字符，跳过地址里的 `http://` /
/// `https://`（地址本身可能含数字），状态码限 100–599。
fn http_status(lower: &str) -> Option<u16> {
    let mut rest = lower;
    while let Some(at) = rest.find("http") {
        let after = rest.get(at + 4..)?;
        if !(after.starts_with(':') || after.starts_with("s:")) {
            let window: String = after.chars().take(32).collect();
            let status = window
                .split(|ch: char| !ch.is_ascii_digit())
                .filter(|digits| digits.len() == 3)
                .find_map(|digits| digits.parse::<u16>().ok())
                .filter(|status| (100..=599).contains(status));
            if status.is_some() {
                return status;
            }
        }
        rest = after;
    }
    None
}

/// 每个本机任务的换发次数限制。
#[derive(Default)]
pub(super) struct Attempts {
    recent: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl Attempts {
    /// 记一次换发；时间窗内已达上限时返回 `false`（不换发）。
    pub(super) fn allow(&self, local_id: &str, now: Instant) -> bool {
        let mut recent = self
            .recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recent.retain(|_, stamps| {
            while stamps
                .front()
                .is_some_and(|stamp| now.saturating_duration_since(*stamp) > RENEWAL_WINDOW)
            {
                stamps.pop_front();
            }
            !stamps.is_empty()
        });
        let stamps = recent.entry(local_id.to_owned()).or_default();
        if stamps.len() >= MAX_RENEWALS {
            return false;
        }
        stamps.push_back(now);
        true
    }
}

/// 合并同一本机任务的多条续签请求（保持首次出现的顺序）；交付侧故障优先，换发时要排除故障域名。
pub(super) fn coalesce(jobs: Vec<(String, Failure)>) -> Vec<(String, Failure)> {
    let mut out: Vec<(String, Failure)> = Vec::with_capacity(jobs.len());
    for (local_id, failure) in jobs {
        match out.iter_mut().find(|(id, _)| *id == local_id) {
            Some((_, existing)) => {
                if failure == Failure::Delivery {
                    *existing = Failure::Delivery;
                }
            }
            None => out.push((local_id, failure)),
        }
    }
    out
}
