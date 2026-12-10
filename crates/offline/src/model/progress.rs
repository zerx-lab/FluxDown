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
    /// 已经显示过的下限：新样本（字节可能小于上一次的外推值）到达时，显示值不会回退到它以下。
    floor: u64,
}

impl Tracked {
    /// `at` 时刻的显示字节：最后一份样本 + 外推，且不小于 `floor`。
    ///
    /// 外推只用来平滑进度条，不能比服务端更早宣布完成：总量已知时封顶 `total - 1`
    /// （服务端自己报告已到总量的除外），100% 只在阶段翻转后出现。停滞后不再增长，
    /// 但停在封顶的外推值上而不是回落，进度条不会倒退。
    fn display_at(&self, at: Instant, total: Option<u64>) -> u64 {
        let age = at.saturating_duration_since(self.last.received);
        let extra = self.speed.map_or(0, |speed| {
            // `f64 as u64` 饱和：负数 / NaN 为 0，过大为 `u64::MAX`。
            (speed * age.min(MAX_EXTRAPOLATION).as_secs_f64()) as u64
        });
        let shown = self.last.bytes.saturating_add(extra).max(self.floor);
        match total {
            Some(total) if self.last.bytes >= total => shown.min(total),
            Some(total) => shown.min(total.saturating_sub(1)),
            None => shown,
        }
    }

    fn advance(&mut self, next: Sample, total: Option<u64>) {
        let prev = self.last;
        let reported = match (prev.reported_ms, next.reported_ms) {
            (Some(before), Some(after)) => Some((before, after)),
            _ => None,
        };
        // 上报时间比已记下的更早：迟到的旧数据，整份忽略。
        if reported.is_some_and(|(before, after)| after < before) {
            return;
        }
        if next.bytes < prev.bytes {
            // 服务端字节真的回退（换租约基线 / 重新开始）：旧速度与显示下限都不再适用。
            *self = Self {
                last: next,
                speed: None,
                floor: next.bytes,
            };
            return;
        }
        // 只有字节变化才算新样本：`updatedAt` 变了而字节没变（心跳、状态更新）不能拉低速度，
        // 间隔仍从上一次字节变化算起。
        if next.bytes == prev.bytes {
            return;
        }
        // 有两份上报时间就用它们的差；否则（旧云端）用本地收到的时间差。
        let elapsed = match reported {
            Some((before, after)) => (after - before) as f64 / 1000.0,
            None => next
                .received
                .saturating_duration_since(prev.received)
                .as_secs_f64(),
        };
        let floor = self.display_at(next.received, total);
        if elapsed > 0. {
            let instant = (next.bytes - prev.bytes) as f64 / elapsed;
            self.speed = Some(match self.speed {
                Some(old) => SMOOTHING * instant + (1. - SMOOTHING) * old,
                None => instant,
            });
        }
        self.last = next;
        self.floor = floor;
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
                        floor: sample.bytes,
                    });
                }
                Entry::Occupied(mut slot) => slot.get_mut().advance(sample, known_total(task)),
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
        let total = known_total(task);
        let bytes_done = entry.display_at(now, total);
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

fn known_total(task: &OfflineTaskDto) -> Option<u64> {
    task.bytes_total.filter(|total| *total > 0)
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
        // 接近总量时封顶在总量差 1 字节（100% 留给阶段翻转），剩余时间不为 0。
        let near_end = fetching(99 * MB, Some(100 * MB), Some(&at(20)));
        tracker.sync(std::slice::from_ref(&near_end), secs(base, 10));
        let live = tracker.live(&near_end, secs(base, 20)).unwrap();
        assert_eq!(live.bytes_done, 100 * MB - 1);
        assert_eq!(live.eta_secs, Some(1));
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
        // 停滞：没有速度与剩余时间，也不再增长；停在外推上限（1 MB/s × 15 s）而不是回落。
        assert_eq!(
            (stalled.speed, stalled.eta_secs, stalled.bytes_done),
            (None, None, 25 * MB)
        );
        assert_eq!(stalled.bytes_done, edge.bytes_done);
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
    fn heartbeat_without_new_bytes_does_not_drag_the_speed_down() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), Some(&at(0)))], base);
        tracker.sync(
            &[fetching(10 * MB, Some(100 * MB), Some(&at(10)))],
            secs(base, 10),
        );
        // `updatedAt` 往前走了，字节没动：不是新速度样本，速度与外推起点都不变。
        let beat = fetching(10 * MB, Some(100 * MB), Some(&at(20)));
        tracker.sync(std::slice::from_ref(&beat), secs(base, 20));
        let live = tracker.live(&beat, secs(base, 20)).unwrap();
        assert_eq!(live.speed, Some(MB as f64));
        assert_eq!(live.bytes_done, 20 * MB);
        // 下一次字节变化：间隔从上一次字节变化（第 10 秒）算起，20 MB / 20 s = 1 MB/s。
        let next = fetching(30 * MB, Some(100 * MB), Some(&at(30)));
        tracker.sync(std::slice::from_ref(&next), secs(base, 30));
        let live = tracker.live(&next, secs(base, 30)).unwrap();
        assert_eq!(live.speed, Some(MB as f64));
        assert_eq!(live.bytes_done, 30 * MB);
    }

    #[test]
    fn display_never_goes_backwards_when_a_lower_sample_arrives() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(1000 * MB), Some(&at(0)))], base);
        // 5 MB/s；到第 10 秒外推到 100 MB。
        tracker.sync(
            &[fetching(50 * MB, Some(1000 * MB), Some(&at(10)))],
            secs(base, 0),
        );
        let before = tracker
            .live(&fetching(50 * MB, Some(1000 * MB), None), secs(base, 10))
            .unwrap()
            .bytes_done;
        assert_eq!(before, 100 * MB);
        // 新样本只有 80 MB（外推高估了）：显示值停在已显示过的位置，之后才继续增长。
        let lower = fetching(80 * MB, Some(1000 * MB), Some(&at(20)));
        tracker.sync(std::slice::from_ref(&lower), secs(base, 10));
        let mut last = 0;
        for second in 10..=40 {
            let shown = tracker.live(&lower, secs(base, second)).unwrap().bytes_done;
            assert!(shown >= last, "t={second}: {shown} < {last}");
            last = shown;
        }
        assert_eq!(
            tracker.live(&lower, secs(base, 10)).unwrap().bytes_done,
            100 * MB
        );
        assert!(last > 100 * MB);
    }

    #[test]
    fn extrapolation_never_reaches_the_total_before_the_phase_flips() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), Some(&at(0)))], base);
        let t = fetching(90 * MB, Some(100 * MB), Some(&at(10)));
        tracker.sync(std::slice::from_ref(&t), base);
        // 9 MB/s：外推 2 秒就越过总量，但显示封顶在总量差 1 字节。
        for second in 0..=40 {
            let live = tracker.live(&t, secs(base, second)).unwrap();
            assert!(live.bytes_done < 100 * MB, "t={second}");
        }
        // 阶段翻转后任务不再被跟踪，行显示服务端自己的数字。
        let uploading = task("a", OfflinePhase::Uploading, 100 * MB, Some(100 * MB), None);
        tracker.sync(std::slice::from_ref(&uploading), secs(base, 41));
        assert!(tracker.live(&uploading, secs(base, 41)).is_none());
    }

    #[test]
    fn a_lower_server_baseline_resets_the_floor_too() {
        let base = Instant::now();
        let mut tracker = ProgressTracker::default();
        tracker.sync(&[fetching(0, Some(100 * MB), Some(&at(0)))], base);
        tracker.sync(
            &[fetching(40 * MB, Some(100 * MB), Some(&at(10)))],
            secs(base, 0),
        );
        // 回队换租约基线：字节真的变少，显示随之回到服务端值，而不是卡在旧外推值。
        let rebased = fetching(10 * MB, Some(100 * MB), Some(&at(30)));
        tracker.sync(std::slice::from_ref(&rebased), secs(base, 8));
        let live = tracker.live(&rebased, secs(base, 8)).unwrap();
        assert_eq!((live.bytes_done, live.speed), (10 * MB, None));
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
