//! 全局、队列、任务三级下载限速器，以及叠加在上面的临时上限。
//!
//! 队列设置由调用方传入，这里不读队列记录，也不碰 BT 会话。

use std::collections::HashMap;

use crate::speed_limiter::SpeedLimiter;

pub(super) struct TaskLimits {
    /// 未单独限速的队列共用的全局限速器。
    global: SpeedLimiter,
    /// 持久化配置中的常规全局下载限速（B/s，0 = 不限）。
    base_download_bps: u64,
    /// 持久化配置中的常规全局 BT 上传限速（B/s，0 = 不限）。
    base_upload_bps: u64,
    /// 纯内存临时上限（如游戏模式），与常规限速取更严格者。
    throttle_download_bps: Option<u64>,
    throttle_upload_bps: Option<u64>,
    /// 设过限速的队列按需创建。
    queues: HashMap<String, SpeedLimiter>,
    /// 在跑任务持有的限速器，供编辑任务限速时热更新。
    tasks: HashMap<String, SpeedLimiter>,
}

impl TaskLimits {
    pub(super) fn new(download_bps: u64, upload_bps: u64) -> Self {
        let global = SpeedLimiter::new(download_bps);
        global.spawn_refill_task();
        Self {
            global,
            base_download_bps: download_bps,
            base_upload_bps: upload_bps,
            throttle_download_bps: None,
            throttle_upload_bps: None,
            queues: HashMap::new(),
            tasks: HashMap::new(),
        }
    }

    pub(super) const fn download_bps(&self) -> u64 {
        capped_limit(self.base_download_bps, self.throttle_download_bps)
    }

    pub(super) const fn upload_bps(&self) -> u64 {
        capped_limit(self.base_upload_bps, self.throttle_upload_bps)
    }

    /// 队列限速折算为 B/s；队列值 ≤0（= 不限制）回落到全局限速。在跑任务持有的
    /// 队列限速器热更新时必须遵循同一语义，否则会绕过全局限速。
    pub(super) fn queue_bps(&self, queue_kbps: i64) -> u64 {
        match u64::try_from(queue_kbps) {
            Ok(kbps) if kbps > 0 => {
                capped_limit(kbps.saturating_mul(1024), self.throttle_download_bps)
            }
            _ => self.download_bps(),
        }
    }

    pub(super) const fn base_download_bps(&self) -> u64 {
        self.base_download_bps
    }

    pub(super) fn set_base_download(&mut self, bps: u64) {
        self.base_download_bps = bps;
    }

    pub(super) fn set_base_upload(&mut self, bps: u64) {
        self.base_upload_bps = bps;
    }

    /// 返回下载方向的上限是否改变。
    pub(super) fn set_throttle(
        &mut self,
        download_bps: Option<u64>,
        upload_bps: Option<u64>,
    ) -> bool {
        let download_bps = download_bps.filter(|&bps| bps > 0);
        let changed = self.throttle_download_bps != download_bps;
        self.throttle_download_bps = download_bps;
        self.throttle_upload_bps = upload_bps.filter(|&bps| bps > 0);
        changed
    }

    /// 把当前生效值推给全局和全部队列限速器。独立限速的队列同样受临时上限夹紧。
    pub(super) fn apply(&self, queue_kbps: impl Fn(&str) -> i64) {
        self.global.set_limit(self.download_bps());
        for (queue_id, limiter) in &self.queues {
            limiter.set_limit(self.queue_bps(queue_kbps(queue_id)));
        }
    }

    /// 队列限速改变：已有限速器就地更新，在跑任务立即生效。
    pub(super) fn set_queue(&self, queue_id: &str, queue_kbps: i64) {
        if let Some(limiter) = self.queues.get(queue_id) {
            limiter.set_limit(self.queue_bps(queue_kbps));
        }
    }

    pub(super) fn remove_queue(&mut self, queue_id: &str) {
        self.queues.remove(queue_id);
    }

    /// 队列有正的限速时用独立限速器（首次使用时创建），否则用全局限速器。
    pub(super) fn for_queue(&mut self, queue_id: &str, queue_kbps: i64) -> SpeedLimiter {
        if queue_kbps <= 0 {
            return self.global.clone();
        }
        let limit_bps = self.queue_bps(queue_kbps);
        self.queues
            .entry(queue_id.to_string())
            .or_insert_with(|| {
                let limiter = SpeedLimiter::new(limit_bps);
                limiter.spawn_refill_task();
                limiter
            })
            .clone()
    }

    /// 新一轮运行的限速器：队列限速叠加任务级限速（0 = 不设）。
    pub(super) fn for_task(
        &mut self,
        task_id: &str,
        queue_id: &str,
        queue_kbps: i64,
        task_bps: u64,
    ) -> SpeedLimiter {
        let limiter = self
            .for_queue(queue_id, queue_kbps)
            .with_task_override(task_bps);
        self.tasks.insert(task_id.to_owned(), limiter.clone());
        limiter
    }

    pub(super) fn set_task(&self, task_id: &str, task_bps: u64) {
        if let Some(limiter) = self.tasks.get(task_id) {
            limiter.set_task_override(task_bps);
        }
    }

    pub(super) fn release_task(&mut self, task_id: &str) {
        self.tasks.remove(task_id);
    }

    #[cfg(test)]
    pub(super) fn tracks(&self, task_id: &str) -> bool {
        self.tasks.contains_key(task_id)
    }
}

/// 常规限速与临时上限叠加后的生效限速（B/s，0 = 不限）。
///
/// 上限为 `None` 或 `Some(0)` 时不覆盖；常规为 0 时直接取上限；两者皆非零时取更严格者，
/// 不会因进入游戏模式而放宽用户的常规限速。
const fn capped_limit(base: u64, cap: Option<u64>) -> u64 {
    match cap {
        Some(limit) if limit > 0 => {
            if base == 0 || limit < base {
                limit
            } else {
                base
            }
        }
        _ => base,
    }
}

#[cfg(test)]
mod tests {
    use super::capped_limit;

    #[test]
    fn the_stricter_nonzero_limit_wins() {
        for (base, cap, expected) in [
            (0, None, 0),
            (0, Some(0), 0),
            (0, Some(2_000_000), 2_000_000),
            (5_000_000, None, 5_000_000),
            (5_000_000, Some(0), 5_000_000),
            (5_000_000, Some(2_000_000), 2_000_000),
            (1_000_000, Some(2_000_000), 1_000_000),
        ] {
            assert_eq!(capped_limit(base, cap), expected, "{base} {cap:?}");
        }
    }
}
