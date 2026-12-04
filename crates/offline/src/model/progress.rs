//! 下载阶段任务的实时进度：按任务 id 保存进度样本，估算速度、外推进度、剩余时间。
//!
//! 离线节点约每 10 秒上报一次进度，页面每 5 秒拉一次列表，所以相邻两次拉取之间进度往往不变。
//! 这里用相邻两份「新」样本的 `bytes_done` 差 / 上报时间差得到瞬时速度并做指数平滑；
//! 两次上报之间按速度从「本地收到新样本的时刻」外推显示进度，让进度条平滑走动。
//! 纯模型：时间由调用方传入（`Instant`），不依赖 GPUI，可单测。

use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    time::{Duration, Instant},
};

use fluxdown_protocol::{OfflinePhase, OfflineTaskDto};
use jiff::Timestamp;

/// 离线节点上报进度的大致周期。
pub(crate) const REPORT_PERIOD: Duration = Duration::from_secs(10);
/// 超过这么久没有新样本视为停滞：速度显示「-」，不再外推。
pub(crate) const STALL_AFTER: Duration = Duration::from_secs(30);
/// 外推时长上限（约 1.5 个上报周期）：上报迟到时进度条不会无限往前跑。
const MAX_EXTRAPOLATION: Duration = Duration::from_secs(REPORT_PERIOD.as_secs() * 3 / 2);
/// 指数平滑系数：新瞬时速度占的权重。
const SMOOTHING: f64 = 0.5;

/// 一份进度样本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sample {
    bytes: u64,
    /// 云端 `updatedAt` 的 Unix 毫秒；旧云端不发送，为 `None`。
    reported_ms: Option<i64>,
    /// 本地收到这份样本的时刻。
    received: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tracked {
    last: Sample,
    /// 平滑后的速度（字节 / 秒）；只有一份样本时没有。
    speed: Option<f64>,
}

impl Tracked {
    fn advance(&mut self, next: Sample) {
        let prev = self.last;
        if next.bytes < prev.bytes {
            // 已下载量回退：任务重试 / 重新开始，旧速度不再适用。
            *self = Self {
                last: next,
                speed: None,
            };
            return;
        }
        let (fresh, elapsed) = match (prev.reported_ms, next.reported_ms) {
            (Some(before), Some(after)) => (after > before, (after - before) as f64 / 1000.0),
            // 旧云端（或之前没有时间戳）：只有已下载量变化才算新上报，间隔取本地收到时间差。
            _ => (
                next.bytes != prev.bytes,
                next.received
                    .saturating_duration_since(prev.received)
                    .as_secs_f64(),
            ),
        };
        if !fresh || elapsed <= 0. {
            return;
        }
        let instant = (next.bytes - prev.bytes) as f64 / elapsed;
        self.speed = Some(match self.speed {
            Some(old) => SMOOTHING * instant + (1. - SMOOTHING) * old,
            None => instant,
        });
        self.last = next;
    }
}

/// 某一刻展示用的实时进度。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Live {
    /// 外推后的已下载字节（不超过总量）。
    pub(crate) bytes_done: u64,
    /// 平滑后的速度（字节 / 秒）；只有一份样本 / 停滞时为 `None`。
    pub(crate) speed: Option<f64>,
    /// 剩余秒数（向上取整）；总量未知或速度为 0 / 未知时为 `None`。
    pub(crate) eta_secs: Option<u64>,
}

/// 按任务 id 保存进度样本。只跟踪下载阶段（`Fetching`）的任务。
#[derive(Debug, Default)]
pub(crate) struct ProgressTracker {
    entries: HashMap<String, Tracked>,
}

impl ProgressTracker {
    /// 列表变化后同步：下载阶段的任务记入新样本，已结束 / 换了阶段 / 已不在列表里的丢弃样本。
    pub(crate) fn sync(&mut self, tasks: &[OfflineTaskDto], now: Instant) {
        let live: HashSet<&str> = tasks
            .iter()
            .filter(|task| task.phase == OfflinePhase::Fetching)
            .map(|task| task.id.as_str())
            .collect();
        self.entries.retain(|id, _| live.contains(id.as_str()));
        for task in tasks
            .iter()
            .filter(|task| task.phase == OfflinePhase::Fetching)
        {
            let sample = Sample {
                bytes: task.bytes_done,
                reported_ms: task.updated_at.as_deref().and_then(parse_millis),
                received: now,
            };
            match self.entries.entry(task.id.clone()) {
                Entry::Vacant(slot) => {
                    slot.insert(Tracked {
                        last: sample,
                        speed: None,
                    });
                }
                Entry::Occupied(mut slot) => slot.get_mut().advance(sample),
            }
        }
    }

    /// 账号变化等：丢弃全部样本。
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    /// 是否有正在跟踪的下载（需要每秒重绘）。
    pub(crate) fn is_live(&self) -> bool {
        !self.entries.is_empty()
    }

    /// `now` 时刻的展示进度；任务不在跟踪中（非下载阶段）返回 `None`。
    pub(crate) fn live(&self, task: &OfflineTaskDto, now: Instant) -> Option<Live> {
        let entry = self.entries.get(&task.id)?;
        let age = now.saturating_duration_since(entry.last.received);
        let speed = entry.speed.filter(|_| age <= STALL_AFTER);
        let total = task.bytes_total.filter(|total| *total > 0);
        let mut bytes_done = entry.last.bytes;
        if let Some(speed) = speed {
            let extra = speed * age.min(MAX_EXTRAPOLATION).as_secs_f64();
            // `f64 as u64` 饱和：负数 / NaN 为 0，过大为 `u64::MAX`。
            bytes_done = bytes_done.saturating_add(extra as u64);
        }
        if let Some(total) = total {
            bytes_done = bytes_done.min(total);
        }
        let eta_secs = match (speed, total) {
            (Some(speed), Some(total)) if speed > 0. => {
                Some((total.saturating_sub(bytes_done) as f64 / speed).ceil() as u64)
            }
            _ => None,
        };
        Some(Live {
            bytes_done,
            speed,
            eta_secs,
        })
    }
}

fn parse_millis(raw: &str) -> Option<i64> {
    raw.trim()
        .parse::<Timestamp>()
        .ok()
        .map(Timestamp::as_millisecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1_000_000;

    fn task(
        id: &str,
        phase: OfflinePhase,
        done: u64,
        total: Option<u64>,
        updated_at: Option<&str>,
    ) -> OfflineTaskDto {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": id,
            "source": {"kind": "http"},
            "phase": serde_json::to_value(phase).unwrap(),
            "bytesDone": done,
            "bytesTotal": total,
            "createdAt": "2026-12-04T00:00:00Z",
            "updatedAt": updated_at,
        }))
        .unwrap()
    }

    fn fetching(done: u64, total: Option<u64>, updated_at: Option<&str>) -> OfflineTaskDto {
        task("a", OfflinePhase::Fetching, done, total, updated_at)
    }

    fn at(seconds: u64) -> String {
        format!("2026-12-04T00:{:02}:{:02}Z", seconds / 60, seconds % 60)
    }

    fn secs(base: Instant, seconds: u64) -> Instant {
        base + Duration::from_secs(seconds)
    }

    #[test]
    fn first_sample_has_no_speed_or_eta() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        let t = fetching(10 * MB, Some(100 * MB), Some(&at(0)));
        tracker.sync(std::slice::from_ref(&t), base);
        let live = tracker.live(&t, secs(base, 3)).unwrap();
        assert_eq!(live.bytes_done, 10 * MB);
        assert_eq!((live.speed, live.eta_secs), (None, None));
    }

    #[test]
    fn speed_comes_from_the_reported_time_difference() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), Some(&at(0)))], base);
        // 云端 10 秒前后的两份样本；本地到达间隔只有 4 秒，不影响速度。
        let t = fetching(20 * MB, Some(100 * MB), Some(&at(10)));
        tracker.sync(std::slice::from_ref(&t), secs(base, 4));
        let live = tracker.live(&t, secs(base, 4)).unwrap();
        assert_eq!(live.speed, Some(2. * MB as f64));
        assert_eq!(live.bytes_done, 20 * MB);
        // 剩 80 MB / 2 MB/s = 40 秒。
        assert_eq!(live.eta_secs, Some(40));
    }

    #[test]
    fn speed_is_smoothed_across_reports() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, None, Some(&at(0)))], base);
        tracker.sync(&[fetching(10 * MB, None, Some(&at(10)))], secs(base, 10));
        // 第二个区间 30 MB / 10 s = 3 MB/s，与上一次的 1 MB/s 各占一半。
        let t = fetching(40 * MB, None, Some(&at(20)));
        tracker.sync(std::slice::from_ref(&t), secs(base, 20));
        let live = tracker.live(&t, secs(base, 20)).unwrap();
        assert_eq!(live.speed, Some(2. * MB as f64));
        // 总量未知：没有剩余时间。
        assert_eq!(live.eta_secs, None);
    }

    #[test]
    fn unchanged_redelivery_does_not_move_the_baseline() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), Some(&at(0)))], base);
        let report = fetching(10 * MB, Some(100 * MB), Some(&at(10)));
        tracker.sync(std::slice::from_ref(&report), secs(base, 10));
        // 5 秒后的轮询拿到同一份上报：样本不变，外推仍从第一次收到它的时刻算起。
        tracker.sync(std::slice::from_ref(&report), secs(base, 15));
        let live = tracker.live(&report, secs(base, 15)).unwrap();
        assert_eq!(live.speed, Some(MB as f64));
        assert_eq!(live.bytes_done, 15 * MB);
    }

    #[test]
    fn older_report_time_is_ignored() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, None, Some(&at(10)))], base);
        let stale = fetching(5 * MB, None, Some(&at(5)));
        tracker.sync(std::slice::from_ref(&stale), secs(base, 5));
        let live = tracker.live(&stale, secs(base, 5)).unwrap();
        assert_eq!((live.speed, live.bytes_done), (None, 0));
    }

    #[test]
    fn bytes_going_backwards_restarts_the_estimate() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), Some(&at(0)))], base);
        tracker.sync(
            &[fetching(30 * MB, Some(100 * MB), Some(&at(10)))],
            secs(base, 10),
        );
        let retried = fetching(5 * MB, Some(100 * MB), Some(&at(20)));
        tracker.sync(std::slice::from_ref(&retried), secs(base, 20));
        let live = tracker.live(&retried, secs(base, 20)).unwrap();
        assert_eq!((live.speed, live.bytes_done), (None, 5 * MB));
    }

    #[test]
    fn missing_report_time_falls_back_to_local_arrival() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), None)], base);
        // 已下载量没变：无法区分「还没上报」与「没进展」，不算新样本。
        tracker.sync(&[fetching(0, Some(100 * MB), None)], secs(base, 5));
        assert_eq!(
            tracker
                .live(&fetching(0, Some(100 * MB), None), secs(base, 5))
                .unwrap()
                .speed,
            None
        );
        // 10 秒后量变了：间隔取本地到达时间差（相对第一份样本）。
        let t = fetching(50 * MB, Some(100 * MB), None);
        tracker.sync(std::slice::from_ref(&t), secs(base, 10));
        let live = tracker.live(&t, secs(base, 10)).unwrap();
        assert_eq!(live.speed, Some(5. * MB as f64));
        assert_eq!(live.eta_secs, Some(10));
    }

    #[test]
    fn extrapolation_is_capped_by_time_and_by_the_total() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), Some(&at(0)))], base);
        let t = fetching(10 * MB, Some(100 * MB), Some(&at(10)));
        tracker.sync(std::slice::from_ref(&t), base);
        // 1 MB/s，外推 7 秒：+7 MB。
        assert_eq!(tracker.live(&t, secs(base, 7)).unwrap().bytes_done, 17 * MB);
        // 迟到很久（但未到停滞）：外推封顶 15 秒。
        assert_eq!(
            tracker.live(&t, secs(base, 25)).unwrap().bytes_done,
            25 * MB
        );
        // 接近总量时不超过总量。
        let near_end = fetching(99 * MB, Some(100 * MB), Some(&at(20)));
        tracker.sync(std::slice::from_ref(&near_end), secs(base, 10));
        let live = tracker.live(&near_end, secs(base, 20)).unwrap();
        assert_eq!(live.bytes_done, 100 * MB);
        assert_eq!(live.eta_secs, Some(0));
    }

    #[test]
    fn long_silence_counts_as_stalled() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), Some(&at(0)))], base);
        let t = fetching(10 * MB, Some(100 * MB), Some(&at(10)));
        tracker.sync(std::slice::from_ref(&t), base);
        let edge = tracker.live(&t, base + STALL_AFTER).unwrap();
        assert!(edge.speed.is_some());
        let stalled = tracker
            .live(&t, base + STALL_AFTER + Duration::from_millis(1))
            .unwrap();
        // 停滞：不外推、没有速度与剩余时间，停在最后一份样本。
        assert_eq!(
            (stalled.speed, stalled.eta_secs, stalled.bytes_done),
            (None, None, 10 * MB)
        );
    }

    #[test]
    fn remaining_is_zero_when_bytes_exceed_the_total() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(50 * MB), Some(&at(0)))], base);
        // 坏数据：已下载量大于总量。
        let t = fetching(80 * MB, Some(50 * MB), Some(&at(10)));
        tracker.sync(std::slice::from_ref(&t), base);
        let live = tracker.live(&t, base).unwrap();
        assert_eq!((live.bytes_done, live.eta_secs), (50 * MB, Some(0)));
    }

    #[test]
    fn zero_speed_has_no_eta() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(MB, Some(100 * MB), Some(&at(0)))], base);
        let t = fetching(MB, Some(100 * MB), Some(&at(10)));
        tracker.sync(std::slice::from_ref(&t), base);
        let live = tracker.live(&t, base).unwrap();
        assert_eq!((live.speed, live.eta_secs), (Some(0.), None));
    }

    #[test]
    fn samples_are_dropped_when_a_task_ends_or_disappears() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        let running = [
            task("a", OfflinePhase::Fetching, MB, None, None),
            task("b", OfflinePhase::Fetching, MB, None, None),
            task("c", OfflinePhase::Uploading, MB, None, None),
        ];
        tracker.sync(&running, base);
        assert!(tracker.is_live());
        assert!(tracker.live(&running[2], base).is_none());
        // a 结束、b 不在列表里：全部丢弃。
        tracker.sync(&[task("a", OfflinePhase::Done, MB, None, None)], base);
        assert!(!tracker.is_live());
        assert!(tracker.live(&running[0], base).is_none());
        assert!(tracker.live(&running[1], base).is_none());
    }

    #[test]
    fn clear_drops_everything() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(MB, None, None)], base);
        tracker.clear();
        assert!(!tracker.is_live());
    }

    #[test]
    fn unparsable_report_time_counts_as_missing() {
        assert_eq!(parse_millis("garbage"), None);
        assert_eq!(parse_millis(""), None);
        assert_eq!(parse_millis("1970-01-01T00:00:01Z"), Some(1000));
    }
}
