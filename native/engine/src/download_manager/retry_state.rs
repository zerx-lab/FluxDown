//! 任务自动重试的内存状态：次数、已排程的定时器和一次性备用链路。
//!
//! 「该不该重试」要看库里的任务行，由 manager 判断；这里只记账。

use std::collections::HashMap;
#[cfg(feature = "plugins")]
use std::collections::HashSet;
#[cfg(feature = "plugins")]
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::mpsc;

#[cfg(feature = "plugins")]
use super::INTERCEPT_RETRY_LIMIT;
use super::{
    DEFAULT_AUTO_RETRY_BASE_DELAY_SECS, DEFAULT_MAX_TASK_AUTO_RETRIES, MAX_AUTO_RETRY_DELAY_SECS,
};

pub(super) struct RetryState {
    /// 最大自动重试次数（config `max_auto_retries`）。
    /// `-1` = 无限重试，`0` = 关闭，`1..=10` = 次数上限。
    max_retries: i32,
    /// 基础延迟（秒，config `auto_retry_delay_secs`）。实际延迟 = base × attempt，`0` = 立即。
    base_delay_secs: u64,
    /// 本轮手动周期内已自动重试的次数。
    counts: HashMap<String, u32>,
    /// 拦截器 failed 阶段插件重试的独立额度，与 `counts` 互不影响。
    #[cfg(feature = "plugins")]
    interceptor_counts: HashMap<String, u32>,
    /// failed 阶段已发出、尚未被取走的重试标记。
    #[cfg(feature = "plugins")]
    interceptor_marks: Arc<Mutex<HashSet<String>>>,
    due_tx: mpsc::Sender<String>,
    due_rx: Option<mpsc::Receiver<String>>,
    /// 已排程、尚未回流的重试。所在队列仍算占用，否则重试间隙会误报 `queue.drained`。
    scheduled: HashMap<String, ScheduledRetry>,
    /// 上次向宿主上报的「等待重试」任务数。
    reported: u32,
    /// 已排程的备用链路，下次起跑时取走。
    failover: HashMap<String, AutoFailoverTarget>,
    /// 本周期已尝试过的链路。手动恢复 / 重下会清除，自动重试不会。
    attempted: HashMap<String, AutoFailoverAttempts>,
}

impl RetryState {
    pub(super) fn new() -> Self {
        let (due_tx, due_rx) = mpsc::channel(32);
        Self {
            max_retries: DEFAULT_MAX_TASK_AUTO_RETRIES,
            base_delay_secs: DEFAULT_AUTO_RETRY_BASE_DELAY_SECS,
            counts: HashMap::new(),
            #[cfg(feature = "plugins")]
            interceptor_counts: HashMap::new(),
            #[cfg(feature = "plugins")]
            interceptor_marks: Arc::default(),
            due_tx,
            due_rx: Some(due_rx),
            scheduled: HashMap::new(),
            reported: 0,
            failover: HashMap::new(),
            attempted: HashMap::new(),
        }
    }

    /// 到点的重试（任务 ID）；仅取一次。
    pub(super) fn take_due_rx(&mut self) -> Option<mpsc::Receiver<String>> {
        self.due_rx.take()
    }

    pub(super) fn set_max_retries(&mut self, max_retries: i32) {
        self.max_retries = max_retries;
    }

    pub(super) fn set_base_delay_secs(&mut self, secs: u64) {
        self.base_delay_secs = secs;
    }

    #[cfg(feature = "plugins")]
    pub(super) const fn is_enabled(&self) -> bool {
        self.max_retries != 0
    }

    /// 本周期第几次自动重试；尚未自动重试过为 `None`。
    pub(super) fn attempt(&self, task_id: &str) -> Option<u32> {
        self.counts.get(task_id).copied()
    }

    pub(super) fn count(&self, task_id: &str) -> u32 {
        self.attempt(task_id).unwrap_or(0)
    }

    /// 消耗一次自动重试额度，返回第几次；已关闭或用尽时返回 `None`。
    pub(super) fn consume(&mut self, task_id: &str) -> Option<u32> {
        let used = self.count(task_id);
        let allowed = match u32::try_from(self.max_retries) {
            Ok(limit) => used < limit,
            Err(_) => true,
        };
        if !allowed {
            return None;
        }
        let attempt = used.saturating_add(1);
        self.counts.insert(task_id.to_owned(), attempt);
        Some(attempt)
    }

    /// 第 `attempt` 次重试的等待时长。无限重试时至少 1 秒，避免打转。
    pub(super) fn delay(&self, attempt: u32) -> Duration {
        let base = if self.max_retries < 0 {
            self.base_delay_secs.max(1)
        } else {
            self.base_delay_secs
        };
        Duration::from_secs(
            base.saturating_mul(u64::from(attempt))
                .min(MAX_AUTO_RETRY_DELAY_SECS),
        )
    }

    #[cfg(feature = "plugins")]
    pub(super) fn interceptor_marks(&self) -> Arc<Mutex<HashSet<String>>> {
        Arc::clone(&self.interceptor_marks)
    }

    /// 取走 failed 阶段留下的重试标记。
    #[cfg(feature = "plugins")]
    pub(super) fn take_interceptor_mark(&self, task_id: &str) -> bool {
        self.interceptor_marks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(task_id)
    }

    /// 消耗一次拦截器重试额度；用尽时返回 `false`。
    #[cfg(feature = "plugins")]
    pub(super) fn consume_interceptor(&mut self, task_id: &str) -> bool {
        let count = self
            .interceptor_counts
            .entry(task_id.to_owned())
            .or_insert(0);
        if *count >= INTERCEPT_RETRY_LIMIT {
            return false;
        }
        *count += 1;
        true
    }

    /// 排程一次重试，到点后经 [`Self::take_due_rx`] 回流；已有排程被替换。
    pub(super) fn schedule(&mut self, task_id: &str, queue_id: String, delay: Duration) {
        let due = self.due_tx.clone();
        let id = task_id.to_owned();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if due.send(id).await.is_err() {
                // 接收方随 actor/预览生命周期退出，不再需要此一次性通知。
                tracing::debug!("download-manager notification receiver closed");
            }
        })
        .abort_handle();
        self.scheduled
            .insert(task_id.to_owned(), ScheduledRetry { queue_id, timer });
    }

    pub(super) fn cancel(&mut self, task_id: &str) {
        self.scheduled.remove(task_id);
    }

    pub(super) fn is_scheduled(&self, task_id: &str) -> bool {
        self.scheduled.contains_key(task_id)
    }

    /// 任务移到别的队列：停止队列按这里的归属收集。
    pub(super) fn set_queue(&mut self, task_id: &str, queue_id: &str) {
        if let Some(retry) = self.scheduled.get_mut(task_id) {
            queue_id.clone_into(&mut retry.queue_id);
        }
    }

    pub(super) fn reassign_queue(&mut self, from: &str, to: &str) {
        for retry in self.scheduled.values_mut() {
            if retry.queue_id == from {
                to.clone_into(&mut retry.queue_id);
            }
        }
    }

    /// 等待重试的任务与其队列。
    pub(super) fn scheduled(&self) -> impl Iterator<Item = (&str, &str)> {
        self.scheduled
            .iter()
            .map(|(task_id, retry)| (task_id.as_str(), retry.queue_id.as_str()))
    }

    /// 等待重试的任务数与上次上报不同时返回新值，并记为已上报。
    pub(super) fn take_pending_change(&mut self) -> Option<u32> {
        let count = u32::try_from(self.scheduled.len()).unwrap_or(u32::MAX);
        (count != self.reported).then(|| {
            self.reported = count;
            count
        })
    }

    pub(super) fn set_failover(&mut self, task_id: &str, target: AutoFailoverTarget) {
        self.failover.insert(task_id.to_owned(), target);
    }

    #[cfg(any(test, feature = "plugins"))]
    pub(super) fn failover(&self, task_id: &str) -> Option<AutoFailoverTarget> {
        self.failover.get(task_id).copied()
    }

    /// 取走已排程的备用链路；已尝试的链路仍记着。
    pub(super) fn take_failover(&mut self, task_id: &str) -> Option<AutoFailoverTarget> {
        self.failover.remove(task_id)
    }

    pub(super) fn attempted_mut(&mut self, task_id: &str) -> &mut AutoFailoverAttempts {
        self.attempted.entry(task_id.to_owned()).or_default()
    }

    #[cfg(feature = "plugins")]
    pub(super) fn tried_routes(&self, task_id: &str) -> Vec<crate::route::RoutePath> {
        self.attempted
            .get(task_id)
            .map(AutoFailoverAttempts::tried_routes)
            .unwrap_or_default()
    }

    /// 任务的出口变了：备用链路从头算起。
    pub(super) fn forget_failover(&mut self, task_id: &str) {
        self.failover.remove(task_id);
        self.attempted.remove(task_id);
    }

    /// 全局出口变了：全部任务的备用链路从头算起。
    pub(super) fn forget_all_failover(&mut self) {
        self.failover.clear();
        self.attempted.clear();
    }

    /// 用户手动恢复：给一份全新的重试额度。已排程但尚未回流的备用链路保留其目标与单次
    /// 守卫；否则允许新的周期再换路一次。
    pub(super) fn begin_manual_cycle(&mut self, task_id: &str) {
        self.reset_counts(task_id);
        if !self.failover.contains_key(task_id) {
            self.attempted.remove(task_id);
        }
    }

    /// 清掉任务的全部重试状态。
    pub(super) fn forget(&mut self, task_id: &str) {
        self.reset_counts(task_id);
        self.cancel(task_id);
        self.forget_failover(task_id);
        #[cfg(feature = "plugins")]
        self.take_interceptor_mark(task_id);
    }

    fn reset_counts(&mut self, task_id: &str) {
        self.counts.remove(task_id);
        #[cfg(feature = "plugins")]
        self.interceptor_counts.remove(task_id);
    }

    #[cfg(test)]
    pub(super) fn tracks(&self, task_id: &str) -> bool {
        #[cfg(feature = "plugins")]
        if self.interceptor_counts.contains_key(task_id)
            || self
                .interceptor_marks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(task_id)
        {
            return true;
        }
        self.counts.contains_key(task_id)
            || self.scheduled.contains_key(task_id)
            || self.failover.contains_key(task_id)
            || self.attempted.contains_key(task_id)
    }
}

/// 一次已排程的重试。移除、覆盖或随 manager 释放即取消定时器：任务另行恢复后再次失败时，
/// 旧定时器不得提前触发新一轮重试。
struct ScheduledRetry {
    queue_id: String,
    timer: tokio::task::AbortHandle,
}

impl Drop for ScheduledRetry {
    fn drop(&mut self) {
        self.timer.abort();
    }
}

/// `ProxyMode::Auto` 一次性备用链路的目标。手动代理、系统代理和直连在
/// 一个自动恢复周期内各尝试至多一次，避免坏链路之间无限震荡。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AutoFailoverTarget {
    Proxy(crate::route::CandidateSource),
    Direct,
}

impl AutoFailoverTarget {
    #[cfg(feature = "plugins")]
    pub(super) fn route(self) -> crate::route::RoutePath {
        match self {
            Self::Proxy(source) => crate::route::RoutePath::Proxy(source),
            Self::Direct => crate::route::RoutePath::Direct,
        }
    }

    /// Auto 计划路径 → 目标（网卡链路不进 Auto 候选，按直连归类）。
    #[cfg(feature = "plugins")]
    pub(super) fn from_route(route: crate::route::RoutePath) -> Self {
        match route {
            crate::route::RoutePath::Proxy(source) => Self::Proxy(source),
            crate::route::RoutePath::Direct | crate::route::RoutePath::Link(_) => Self::Direct,
        }
    }

    /// 作为一次性备用链路起跑时的路由标签。
    pub(super) fn failover_label(self) -> &'static str {
        use crate::route;
        match self {
            Self::Proxy(source) => route::with_source(route::PROXY_FAILOVER, source),
            Self::Direct => route::DIRECT_FAILOVER,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct AutoFailoverAttempts {
    direct: bool,
    manual: bool,
    system: bool,
}

impl AutoFailoverAttempts {
    pub(super) fn mark_source(&mut self, source: crate::route::CandidateSource) {
        match source {
            crate::route::CandidateSource::ManualFields => self.manual = true,
            crate::route::CandidateSource::System => self.system = true,
        }
    }

    pub(super) fn source_attempted(&self, source: crate::route::CandidateSource) -> bool {
        match source {
            crate::route::CandidateSource::ManualFields => self.manual,
            crate::route::CandidateSource::System => self.system,
        }
    }

    /// 插件解析在本周期内断过的路径同样计入（不再作为下载备用链路的目标）。
    #[cfg(feature = "plugins")]
    pub(super) fn mark_route(&mut self, route: crate::route::RoutePath) {
        match route {
            crate::route::RoutePath::Proxy(source) => self.mark_source(source),
            crate::route::RoutePath::Direct | crate::route::RoutePath::Link(_) => {
                self.direct = true;
            }
        }
    }

    /// 本周期已尝试的路径（插件解析计划不再把它们排为换路目标）。
    #[cfg(feature = "plugins")]
    pub(super) fn tried_routes(&self) -> Vec<crate::route::RoutePath> {
        use crate::route::{CandidateSource, RoutePath};
        [
            (self.direct, RoutePath::Direct),
            (self.manual, RoutePath::Proxy(CandidateSource::ManualFields)),
            (self.system, RoutePath::Proxy(CandidateSource::System)),
        ]
        .into_iter()
        .filter_map(|(tried, route)| tried.then_some(route))
        .collect()
    }
}

pub(super) fn auto_failover_target(
    auto_route: &str,
    error: &str,
    candidate_sources: &[crate::route::CandidateSource],
    network_reachable: bool,
    attempts: &mut AutoFailoverAttempts,
) -> Option<AutoFailoverTarget> {
    if !crate::auto_proxy::is_route_transport_error(error) {
        return None;
    }

    if auto_route.starts_with("proxy") {
        if auto_route.ends_with(":manual") {
            attempts.mark_source(crate::route::CandidateSource::ManualFields);
        } else if auto_route.ends_with(":system") {
            attempts.mark_source(crate::route::CandidateSource::System);
        } else if candidate_sources.len() == 1 {
            attempts.mark_source(candidate_sources[0]);
        }
    } else {
        attempts.direct = true;
    }

    if let Some(source) = candidate_sources
        .iter()
        .copied()
        .find(|source| !attempts.source_attempted(*source))
    {
        attempts.mark_source(source);
        return Some(AutoFailoverTarget::Proxy(source));
    }
    if network_reachable && !attempts.direct {
        attempts.direct = true;
        return Some(AutoFailoverTarget::Direct);
    }
    None
}
