//! 字节、百分比、额度与时间的展示格式化。时间与时区由调用方传入，保证可单测。

use fluxdown_protocol::{OfflinePhase, OfflineQuotaDto, OfflineTaskDto};
use fluxdown_ui_components::size_units;
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

/// 人类可读字节数（沿用全应用的单位偏好：十进制 / IEC）。
pub(crate) fn size_text(bytes: u64) -> String {
    size_units::format_bytes(bytes, 5)
}

/// 整数百分比，`done` 超过 `total`（坏数据）时封顶 100；总量为 0 / 未知时没有百分比。
pub(crate) fn percent(done: u64, total: u64) -> Option<u8> {
    if total == 0 {
        return None;
    }
    let value = u128::from(done.min(total)) * 100 / u128::from(total);
    u8::try_from(value).ok()
}

/// 进度条填充比例 0..=1。
pub(crate) fn fraction(done: u64, total: u64) -> Option<f32> {
    if total == 0 {
        return None;
    }
    Some((done.min(total) as f64 / total as f64) as f32)
}

/// 额度指示的展示数据（云端空间 / 本月取回共用）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuotaUsage {
    pub(crate) used: String,
    pub(crate) total: String,
    pub(crate) fraction: f32,
    /// 额度已经不够用：空间是已用超过总额度（降套餐后可能出现）；取回是已取回达到额度
    /// （不能再取回新文件，额度为 0 时同样如此）。
    pub(crate) over: bool,
}

pub(crate) fn quota_usage(quota: &OfflineQuotaDto) -> QuotaUsage {
    let over = quota.used_bytes > quota.quota_bytes;
    let fraction = fraction(quota.used_bytes, quota.quota_bytes)
        // 总额度为 0：有占用就是满的，没有占用是空的。
        .unwrap_or(if quota.used_bytes > 0 { 1. } else { 0. });
    QuotaUsage {
        used: size_text(quota.used_bytes),
        total: size_text(quota.quota_bytes),
        fraction,
        over,
    }
}

/// 本月取回的展示数据；云端没有提供每月取回额度（旧版服务端，`delivery_resets_at` 为空）时为 `None`。
pub(crate) fn delivery_usage(quota: &OfflineQuotaDto) -> Option<QuotaUsage> {
    quota.delivery_resets_at.as_ref()?;
    let (used, total) = (quota.delivery_used_bytes, quota.delivery_monthly_bytes);
    Some(QuotaUsage {
        used: size_text(used),
        total: size_text(total),
        // 额度为 0（套餐不含取回）：进度条满格。
        fraction: fraction(used, total).unwrap_or(1.),
        over: used >= total,
    })
}

/// 任务行里的体积文本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SizeText {
    /// 没有可显示的体积（刚创建、总量未知）。
    None,
    /// 只有一个数：总量（已完成 / 尚未开始）或已下载量（总量未知）。
    Only(String),
    /// 已下 / 总计。
    Of { done: String, total: String },
}

/// `done` 是展示用的已下载量（下载阶段为外推后的值，其余取云端上报值）。
pub(crate) fn size_label(task: &OfflineTaskDto, done: u64) -> SizeText {
    match task.bytes_total.filter(|total| *total > 0) {
        Some(total) if task.phase == OfflinePhase::Done || done == 0 => {
            SizeText::Only(size_text(total))
        }
        Some(total) => SizeText::Of {
            done: size_text(done.min(total)),
            total: size_text(total),
        },
        None if done > 0 => SizeText::Only(size_text(done)),
        None => SizeText::None,
    }
}

/// 下载速度文本；负数 / NaN / 无穷（坏数据）视为未知。
pub(crate) fn speed_text(bytes_per_second: f64) -> Option<String> {
    if !bytes_per_second.is_finite() || bytes_per_second < 0. {
        return None;
    }
    // `f64 as u64` 饱和：过大为 `u64::MAX`。
    Some(format!("{}/s", size_text(bytes_per_second as u64)))
}

/// 时长的单位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Day,
    Hour,
    Minute,
    Second,
}

/// 时长展示成「主单位 + 次单位」两段（次单位为 0 时省略），如 6 天 23 小时、3 小时 12 分。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) major: (Unit, u64),
    pub(crate) minor: Option<(Unit, u64)>,
}

impl Span {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 3600;
    const DAY: u64 = 86_400;

    /// 剩余下载时间：最细到秒（不足 1 分钟只显示秒）。
    pub(crate) fn eta(secs: u64) -> Self {
        let pair = |major: (Unit, u64), minor: (Unit, u64)| Self {
            major,
            minor: Some(minor).filter(|(_, value)| *value > 0),
        };
        if secs >= Self::DAY {
            pair(
                (Unit::Day, secs / Self::DAY),
                (Unit::Hour, secs % Self::DAY / Self::HOUR),
            )
        } else if secs >= Self::HOUR {
            pair(
                (Unit::Hour, secs / Self::HOUR),
                (Unit::Minute, secs % Self::HOUR / Self::MINUTE),
            )
        } else if secs >= Self::MINUTE {
            pair(
                (Unit::Minute, secs / Self::MINUTE),
                (Unit::Second, secs % Self::MINUTE),
            )
        } else {
            Self {
                major: (Unit::Second, secs),
                minor: None,
            }
        }
    }

    /// 倒计时：最细到分钟；不足 1 分钟返回 `None`（调用方显示「即将」）。
    pub(crate) fn coarse(secs: u64) -> Option<Self> {
        (secs >= Self::MINUTE).then(|| {
            if secs >= Self::HOUR {
                Self::eta(secs - secs % Self::MINUTE)
            } else {
                Self {
                    major: (Unit::Minute, secs / Self::MINUTE),
                    minor: None,
                }
            }
        })
    }
}

/// 保留倒计时的展示数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Retention {
    /// 距清理的时长；不足 1 分钟（含已过期）为 `None`，显示「即将清理」。
    pub(crate) left: Option<Span>,
    /// 不足 24 小时（含已过期）：用警示色。
    pub(crate) urgent: bool,
}

/// 云端保留到期时间（`expires_at`）→ 倒计时。时间由调用方传入；解析失败返回 `None`。
pub(crate) fn retention(expires_at: &str, now: &ZonedDateTime) -> Option<Retention> {
    let at = expires_at.trim().parse::<Timestamp>().ok()?;
    let left = at.as_second().saturating_sub(now.timestamp().as_second());
    // 已过期（负数）按 0 处理。
    let secs = u64::try_from(left).unwrap_or(0);
    Some(Retention {
        left: Span::coarse(secs),
        urgent: secs < Span::DAY,
    })
}

fn localize(raw: &str, now: &ZonedDateTime) -> Option<ZonedDateTime> {
    let timestamp = raw.trim().parse::<Timestamp>().ok()?;
    Some(timestamp.to_zoned_datetime(now.time_zone().clone()))
}

/// 本机时区下的当前时刻。
pub(crate) fn local_now() -> ZonedDateTime {
    Timestamp::now().to_zoned_datetime(TimeZone::system())
}

/// 创建时间短格式：今天只显示时分，今年显示月日 + 时分，更早显示完整日期 + 时分。解析失败返回 `None`。
pub(crate) fn short_datetime(raw: &str, now: &ZonedDateTime) -> Option<String> {
    let at = localize(raw, now)?;
    let pattern = if at.date() == now.date() {
        "%H:%M"
    } else if at.year() == now.year() {
        "%m-%d %H:%M"
    } else {
        "%Y-%m-%d %H:%M"
    };
    Some(at.strftime(pattern).to_string())
}

/// 两个 RFC 3339 时刻之间的整秒数;任一解析失败或结束早于开始返回 `None`。
pub(crate) fn elapsed_secs(start: &str, end: &str) -> Option<u64> {
    let start = start.trim().parse::<Timestamp>().ok()?;
    let end = end.trim().parse::<Timestamp>().ok()?;
    u64::try_from(end.as_second().checked_sub(start.as_second())?).ok()
}

/// 失败后重试的等待时间（`retry_at` 到 `now` 的剩余）；已到点、已过期或解析失败返回 `None`。
pub(crate) fn retry_remaining(retry_at: &str, now: &ZonedDateTime) -> Option<Span> {
    let at = retry_at.trim().parse::<Timestamp>().ok()?;
    let left = at.as_second().saturating_sub(now.timestamp().as_second());
    u64::try_from(left)
        .ok()
        .filter(|secs| *secs > 0)
        .map(Span::eta)
}

/// 平均速度文本:体积 / 用时;体积为 0 或用时不足 1 秒(秒完成)时没有。
pub(crate) fn average_speed_text(bytes: u64, secs: u64) -> Option<String> {
    (bytes > 0 && secs > 0).then(|| format!("{}/s", size_text(bytes / secs)))
}

#[cfg(test)]
mod tests {
    use jiff::tz::Offset;

    use super::*;

    const GB: u64 = 1024 * 1024 * 1024;

    fn now_utc8() -> ZonedDateTime {
        "2026-11-28T09:00:00+08:00"
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(TimeZone::fixed(Offset::constant(8)))
    }

    fn task(phase: OfflinePhase, total: Option<u64>, done: u64) -> OfflineTaskDto {
        serde_json::from_value(serde_json::json!({
            "id": "t",
            "name": "n",
            "source": {"kind": "http"},
            "phase": serde_json::to_value(phase).unwrap(),
            "bytesTotal": total,
            "bytesDone": done,
            "createdAt": "2026-11-28T00:00:00Z",
        }))
        .unwrap()
    }

    fn size_label_of(task: &OfflineTaskDto) -> SizeText {
        size_label(task, task.bytes_done)
    }

    #[test]
    fn sizes_cover_zero_small_and_beyond_two_gigabytes() {
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(1023), "1023 B");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(3 * GB), "3.0 GB");
        assert_eq!(size_text(u64::MAX), "16384.0 PB");
    }

    #[test]
    fn percent_clamps_and_rejects_unknown_totals() {
        assert_eq!(percent(0, 0), None);
        assert_eq!(percent(5, 0), None);
        assert_eq!(percent(0, 100), Some(0));
        assert_eq!(percent(1, 3), Some(33));
        assert_eq!(percent(100, 100), Some(100));
        assert_eq!(percent(500, 100), Some(100));
        assert_eq!(percent(u64::MAX, u64::MAX), Some(100));
        assert_eq!(percent(3 * GB, 6 * GB), Some(50));
    }

    #[test]
    fn fraction_is_bounded() {
        assert_eq!(fraction(1, 0), None);
        assert_eq!(fraction(50, 100), Some(0.5));
        assert_eq!(fraction(200, 100), Some(1.));
    }

    #[test]
    fn elapsed_rejects_bad_or_reversed_times() {
        assert_eq!(
            elapsed_secs("2026-11-28T00:00:00Z", "2026-11-28T08:02:03+08:00"),
            Some(123)
        );
        assert_eq!(
            elapsed_secs("2026-11-28T00:00:00Z", "2026-11-28T00:00:00Z"),
            Some(0)
        );
        assert_eq!(
            elapsed_secs("2026-11-28T00:00:10Z", "2026-11-28T00:00:00Z"),
            None
        );
        assert_eq!(elapsed_secs("garbage", "2026-11-28T00:00:00Z"), None);
        assert_eq!(elapsed_secs("2026-11-28T00:00:00Z", ""), None);
    }

    #[test]
    fn average_speed_needs_bytes_and_time() {
        assert_eq!(average_speed_text(0, 10), None);
        assert_eq!(average_speed_text(10, 0), None);
        assert_eq!(average_speed_text(3 * GB, 2).as_deref(), Some("1.5 GB/s"));
        assert_eq!(
            average_speed_text(u64::MAX, 1).as_deref(),
            Some("16384.0 PB/s")
        );
    }

    #[test]
    fn quota_usage_handles_zero_total_and_overage() {
        let quota = |used, total| OfflineQuotaDto {
            signed_in: true,
            enabled: true,
            quota_bytes: total,
            used_bytes: used,
            retention_days: 7,
            max_concurrent: 2,
            ..OfflineQuotaDto::default()
        };
        let usage = quota_usage(&quota(0, 0));
        assert_eq!((usage.fraction, usage.over), (0., false));
        assert_eq!(usage.total, "0 B");
        let usage = quota_usage(&quota(10, 0));
        assert_eq!((usage.fraction, usage.over), (1., true));
        let usage = quota_usage(&quota(GB, 4 * GB));
        assert_eq!((usage.fraction, usage.over), (0.25, false));
        assert_eq!(usage.used, "1.0 GB");
        let usage = quota_usage(&quota(5 * GB, 4 * GB));
        assert_eq!((usage.fraction, usage.over), (1., true));
    }

    #[test]
    fn delivery_usage_is_hidden_for_old_clouds_and_exhausted_at_the_allowance() {
        let quota = |used, total, resets: Option<&str>| OfflineQuotaDto {
            signed_in: true,
            enabled: true,
            delivery_used_bytes: used,
            delivery_monthly_bytes: total,
            delivery_resets_at: resets.map(str::to_owned),
            ..OfflineQuotaDto::default()
        };
        let resets = Some("2026-12-31T16:00:00Z");
        // 旧版云端没给重置时间：不显示（不能把缺省的 0 当成「不含取回」）。
        assert_eq!(delivery_usage(&quota(0, 0, None)), None);
        let usage = delivery_usage(&quota(GB, 4 * GB, resets)).unwrap();
        assert_eq!((usage.fraction, usage.over), (0.25, false));
        // 刚好用到额度就不能再取回新文件。
        let usage = delivery_usage(&quota(4 * GB, 4 * GB, resets)).unwrap();
        assert_eq!((usage.fraction, usage.over), (1., true));
        // 跨过额度的那个文件照常给：已取回可以超过额度。
        let usage = delivery_usage(&quota(5 * GB, 4 * GB, resets)).unwrap();
        assert_eq!((usage.fraction, usage.over), (1., true));
        // 套餐不含取回：满格、用完。
        let usage = delivery_usage(&quota(0, 0, resets)).unwrap();
        assert_eq!((usage.fraction, usage.over), (1., true));
        assert_eq!(usage.total, "0 B");
    }

    #[test]
    fn size_label_for_each_state() {
        assert_eq!(
            size_label_of(&task(OfflinePhase::Fetching, None, 0)),
            SizeText::None
        );
        assert_eq!(
            size_label_of(&task(OfflinePhase::Fetching, None, 1536)),
            SizeText::Only("1.5 KB".to_owned())
        );
        assert_eq!(
            size_label_of(&task(OfflinePhase::Queued, Some(2 * GB), 0)),
            SizeText::Only("2.0 GB".to_owned())
        );
        assert_eq!(
            size_label_of(&task(OfflinePhase::Fetching, Some(2 * GB), GB)),
            SizeText::Of {
                done: "1.0 GB".to_owned(),
                total: "2.0 GB".to_owned()
            }
        );
        assert_eq!(
            size_label_of(&task(OfflinePhase::Done, Some(3 * GB), 3 * GB)),
            SizeText::Only("3.0 GB".to_owned())
        );
        // 总量为 0 视为未知；已下载量超过总量的坏数据按总量封顶。
        assert_eq!(
            size_label_of(&task(OfflinePhase::Fetching, Some(0), 10)),
            SizeText::Only("10 B".to_owned())
        );
        assert_eq!(
            size_label_of(&task(OfflinePhase::Fetching, Some(100), 900)),
            SizeText::Of {
                done: "100 B".to_owned(),
                total: "100 B".to_owned()
            }
        );
    }

    #[test]
    fn datetime_is_relative_to_the_local_day_and_year() {
        let now = now_utc8();
        assert_eq!(
            short_datetime("2026-11-28T00:30:00+08:00", &now).as_deref(),
            Some("00:30")
        );
        // UTC 11-27 17:00 在 UTC+8 已是 11-28 01:00。
        assert_eq!(
            short_datetime("2026-11-27T17:00:00Z", &now).as_deref(),
            Some("01:00")
        );
        assert_eq!(
            short_datetime("2026-03-02T10:05:00+08:00", &now).as_deref(),
            Some("03-02 10:05")
        );
        assert_eq!(
            short_datetime("2025-12-31T23:59:00+08:00", &now).as_deref(),
            Some("2025-12-31 23:59")
        );
    }

    #[test]
    fn bad_timestamps_yield_nothing() {
        let now = now_utc8();
        for raw in ["", "   ", "yesterday", "2026-13-40T00:00:00Z", "今天"] {
            assert_eq!(short_datetime(raw, &now), None, "{raw:?}");
        }
    }

    #[test]
    fn size_label_follows_the_extrapolated_amount() {
        let running = task(OfflinePhase::Fetching, Some(2 * GB), GB);
        assert_eq!(
            size_label(&running, GB + GB / 2),
            SizeText::Of {
                done: "1.5 GB".to_owned(),
                total: "2.0 GB".to_owned()
            }
        );
        // 外推值为 0（尚无进度）只显示总量。
        assert_eq!(size_label(&running, 0), SizeText::Only("2.0 GB".to_owned()));
    }

    #[test]
    fn speed_text_rejects_bad_numbers() {
        assert_eq!(speed_text(0.).as_deref(), Some("0 B/s"));
        assert_eq!(speed_text(1536.).as_deref(), Some("1.5 KB/s"));
        assert_eq!(speed_text(f64::MAX).as_deref(), Some("16384.0 PB/s"));
        for bad in [-1., f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(speed_text(bad), None, "{bad}");
        }
    }

    fn span(secs: u64) -> (Unit, u64, Option<(Unit, u64)>) {
        let span = Span::eta(secs);
        (span.major.0, span.major.1, span.minor)
    }

    #[test]
    fn eta_spans_pick_two_adjacent_units() {
        assert_eq!(span(0), (Unit::Second, 0, None));
        assert_eq!(span(59), (Unit::Second, 59, None));
        assert_eq!(span(60), (Unit::Minute, 1, None));
        assert_eq!(span(150), (Unit::Minute, 2, Some((Unit::Second, 30))));
        assert_eq!(span(3599), (Unit::Minute, 59, Some((Unit::Second, 59))));
        assert_eq!(span(3600), (Unit::Hour, 1, None));
        assert_eq!(
            span(3600 + 12 * 60 + 59),
            (Unit::Hour, 1, Some((Unit::Minute, 12)))
        );
        assert_eq!(span(86_399), (Unit::Hour, 23, Some((Unit::Minute, 59))));
        assert_eq!(span(86_400), (Unit::Day, 1, None));
        assert_eq!(
            span(3 * 86_400 + 5 * 3600 + 59),
            (Unit::Day, 3, Some((Unit::Hour, 5)))
        );
        // 极大值不溢出。
        assert_eq!(span(u64::MAX).0, Unit::Day);
    }

    #[test]
    fn coarse_spans_never_show_seconds() {
        assert_eq!(Span::coarse(0), None);
        assert_eq!(Span::coarse(59), None);
        let minutes = Span::coarse(60 + 59).unwrap();
        assert_eq!((minutes.major, minutes.minor), ((Unit::Minute, 1), None));
        let hours = Span::coarse(3 * 3600 + 12 * 60 + 59).unwrap();
        assert_eq!(
            (hours.major, hours.minor),
            ((Unit::Hour, 3), Some((Unit::Minute, 12)))
        );
        let days = Span::coarse(6 * 86_400 + 23 * 3600 + 59 * 60 + 59).unwrap();
        assert_eq!(
            (days.major, days.minor),
            ((Unit::Day, 6), Some((Unit::Hour, 23)))
        );
    }

    fn retention_in(left_secs: i64) -> Retention {
        let now = now_utc8();
        let at = now.timestamp().as_second() + left_secs;
        let raw = jiff::Timestamp::from_second(at).unwrap().to_string();
        retention(&raw, &now).unwrap()
    }

    #[test]
    fn retention_counts_down_across_days_and_hours() {
        let r = retention_in(6 * 86_400 + 23 * 3600 + 30);
        assert_eq!(
            r.left.map(|s| (s.major, s.minor)),
            Some(((Unit::Day, 6), Some((Unit::Hour, 23))))
        );
        assert!(!r.urgent);
        let r = retention_in(3 * 3600 + 12 * 60);
        assert_eq!(
            r.left.map(|s| (s.major, s.minor)),
            Some(((Unit::Hour, 3), Some((Unit::Minute, 12))))
        );
        assert!(r.urgent);
    }

    #[test]
    fn retention_turns_urgent_below_a_day() {
        assert!(!retention_in(86_400).urgent);
        assert!(retention_in(86_399).urgent);
        assert!(retention_in(30 * 60).urgent);
    }

    #[test]
    fn retention_under_a_minute_or_expired_reads_as_soon() {
        for left in [59, 1, 0, -1, -86_400, -315_360_000] {
            let r = retention_in(left);
            assert_eq!(r.left, None, "{left}");
            assert!(r.urgent, "{left}");
        }
    }

    #[test]
    fn retention_ignores_unparsable_times() {
        let now = now_utc8();
        for raw in ["", " ", "soon", "2026-13-40T00:00:00Z"] {
            assert_eq!(retention(raw, &now), None, "{raw:?}");
        }
    }

    #[test]
    fn retry_wait_counts_down_in_seconds_and_ends_at_zero() {
        let now = now_utc8();
        // now = 01:00:00Z。
        assert_eq!(
            retry_remaining("2026-11-28T01:00:30Z", &now),
            Some(Span::eta(30))
        );
        assert_eq!(
            retry_remaining(" 2026-11-28T01:02:05Z ", &now),
            Some(Span::eta(125))
        );
        // 已到点 / 已过期 / 解析失败：不显示倒计时。
        for raw in ["2026-11-28T01:00:00Z", "2026-11-28T00:59:00Z", "", "later"] {
            assert_eq!(retry_remaining(raw, &now), None, "{raw:?}");
        }
    }
}
