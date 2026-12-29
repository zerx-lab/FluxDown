//! 社区加速卡片的显示规则（与 Web `account/community.ts` 逐条镜像，两端测试用同一组用例）。

use fluxdown_protocol::{CommunityAccountDto, CommunityStateDto};

pub(crate) const PRIVACY_URL: &str = "https://fluxdown.com/privacy#community";

/// 一行文案：`{time}` 取 `minutes`，`{date}` 取 `at`（Unix 秒），`{n}` 取 `count`。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Line {
    pub key: &'static str,
    pub minutes: u32,
    pub at: Option<i64>,
    pub count: u32,
}

impl Line {
    const fn new(key: &'static str) -> Self {
        Self {
            key,
            minutes: 0,
            at: None,
            count: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Access {
    On,
    Off,
    Unknown,
}

impl Access {
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::On => "communityAccelStatusOn",
            Self::Off => "communityAccelStatusOff",
            Self::Unknown => "communityAccelStatusUnknown",
        }
    }
}

pub(crate) fn acceleration_line(account: &CommunityAccountDto) -> (Access, Line) {
    if let Some(blocked) = &account.blocked {
        let key = match blocked.reason.as_str() {
            "disabled" => "communityBlockedDisabled",
            "banned" => "communityBlockedBanned",
            "rollout" => "communityBlockedRollout",
            "upgrade" => "communityBlockedUpgrade",
            _ => "communityBlockedOther",
        };
        return (Access::Off, Line::new(key));
    }
    let Some(own) = &account.acceleration else {
        return (Access::Unknown, Line::new("communityAccelUnknown"));
    };
    if own.available {
        if let Some(count) = own.device_limit {
            let line = Line {
                count,
                ..Line::new("communityAccelDevicesFull")
            };
            return (Access::Unknown, line);
        }
        let line = match (own.basis.as_deref(), own.enforce_at) {
            (Some("member"), _) => Line::new("communityAccelMember"),
            (Some("sharing"), _) => Line::new("communityAccelSharing"),
            // 规则还没有生效：用不到换来的时长，说明从哪天起需要它。
            (_, Some(at)) => Line {
                at: Some(at),
                ..Line::new("communityAccelOpenUntil")
            },
            (Some("shared"), None) => Line {
                minutes: own.remaining_minutes,
                ..Line::new("communityAccelShared")
            },
            _ => Line::new("communityAccelOpen"),
        };
        return (Access::On, line);
    }
    let line = match own.exchange_percent {
        None => Line::new("communityAccelOff"),
        Some(0) => Line::new("communityAccelOffWhileSharing"),
        Some(percent) => Line {
            minutes: percent.saturating_mul(60) / 100,
            ..Line::new("communityAccelOffRate")
        },
    };
    (Access::Off, line)
}

/// 共享状态：是否算作正在共享 + 文案键；没有开启或还没有数据时为 `None`。
pub(crate) fn sharing_status(state: &CommunityStateDto) -> Option<(bool, &'static str)> {
    let account = state.account.as_ref()?;
    let own = account.acceleration.as_ref()?;
    if !state.sharing || account.blocked.is_some() {
        return None;
    }
    if own.counted_as_sharing {
        return Some((true, "communityStatusSharing"));
    }
    let key = match own.not_counted_reason.as_deref() {
        Some("paused") => "communityStatusPaused",
        Some("offline") => "communityStatusOffline",
        Some("low_upload") => "communityStatusLowUpload",
        Some("suspended") => "communityStatusSuspended",
        Some("no_content") => "communityStatusNoContent",
        _ => "communityStatusPreparing",
    };
    Some((false, key))
}

/// 可选的总上传速度（字节/秒）；`0` = 不限。
pub(crate) const SPEED_CHOICES: [u64; 11] = [
    128 << 10,
    256 << 10,
    512 << 10,
    1 << 20,
    2 << 20,
    5 << 20,
    10 << 20,
    20 << 20,
    50 << 20,
    100 << 20,
    0,
];
/// 可选的每日上传量（字节）；`0` = 不限。
pub(crate) const DAILY_CHOICES: [u64; 10] = [
    1 << 30,
    2 << 30,
    5 << 30,
    10 << 30,
    20 << 30,
    50 << 30,
    100 << 30,
    200 << 30,
    500 << 30,
    0,
];

/// 下拉的选项：当前值不在其中时按大小插入，`0`（不限）始终在最后。
pub(crate) fn limit_choices(choices: &[u64], current: u64) -> Vec<u64> {
    let mut list = choices.to_vec();
    if !list.contains(&current) {
        let at = list
            .iter()
            .position(|choice| *choice == 0 || *choice > current)
            .unwrap_or(list.len());
        list.insert(at, current);
    }
    list
}

const RESET_RETRY_MS: u64 = 60_000;
const RESET_TRIES: u32 = 5;

/// 多久之后重新读取本月数据（毫秒），以及届时已经试过几次。到了重置时刻数据还没有更新
/// （读取失败，或本机时钟偏快）时逐次加倍地再试；`None` = 不再试。
pub(crate) fn reset_wait(resets_at_ms: i64, now_ms: i64, tries: u32) -> Option<(u64, u32)> {
    match u64::try_from(resets_at_ms - now_ms) {
        // 错开一秒，避免两边时钟相差几毫秒时读到上个月。
        Ok(ahead) if ahead > 0 => Some((ahead + 1000, 0)),
        _ if tries < RESET_TRIES => Some((RESET_RETRY_MS << tries, tries + 1)),
        _ => None,
    }
}

/// 时长的文案键与小时、分钟。
pub(crate) fn duration_line(minutes: u32) -> (&'static str, u32, u32) {
    let (hours, rest) = (minutes / 60, minutes % 60);
    let key = match (hours, rest) {
        (0, _) => "communityMinutes",
        (_, 0) => "communityHours",
        _ => "communityHoursMinutes",
    };
    (key, hours, rest)
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{CommunityAccelerationDto, CommunityBlockDto};

    use super::*;

    // 与 web/src/pages/settings/sections/account/community.test.ts 同一组用例。
    fn account(
        acceleration: Option<CommunityAccelerationDto>,
        reason: Option<&str>,
    ) -> CommunityAccountDto {
        CommunityAccountDto {
            blocked: reason.map(|reason| CommunityBlockDto {
                reason: reason.to_owned(),
                ..CommunityBlockDto::default()
            }),
            acceleration,
            ..CommunityAccountDto::default()
        }
    }

    fn on(basis: Option<&str>, remaining: u32, at: Option<i64>) -> CommunityAccelerationDto {
        CommunityAccelerationDto {
            available: true,
            basis: basis.map(str::to_owned),
            remaining_minutes: remaining,
            enforce_at: at,
            ..CommunityAccelerationDto::default()
        }
    }

    fn off(percent: Option<u32>) -> CommunityAccelerationDto {
        CommunityAccelerationDto {
            exchange_percent: percent,
            ..CommunityAccelerationDto::default()
        }
    }

    #[test]
    fn acceleration_lines() {
        let member = Some("member");
        let shared = Some("shared");
        let cases = [
            (
                account(Some(on(member, 0, None)), Some("banned")),
                Access::Off,
                Line::new("communityBlockedBanned"),
            ),
            (
                account(None, Some("later")),
                Access::Off,
                Line::new("communityBlockedOther"),
            ),
            (
                account(None, None),
                Access::Unknown,
                Line::new("communityAccelUnknown"),
            ),
            (
                account(Some(on(member, 0, Some(9))), None),
                Access::On,
                Line::new("communityAccelMember"),
            ),
            (
                account(Some(on(Some("sharing"), 0, Some(9))), None),
                Access::On,
                Line::new("communityAccelSharing"),
            ),
            (
                account(Some(on(shared, 90, Some(9))), None),
                Access::On,
                Line {
                    at: Some(9),
                    ..Line::new("communityAccelOpenUntil")
                },
            ),
            (
                account(Some(on(shared, 90, None)), None),
                Access::On,
                Line {
                    minutes: 90,
                    ..Line::new("communityAccelShared")
                },
            ),
            (
                account(Some(on(None, 0, None)), None),
                Access::On,
                Line::new("communityAccelOpen"),
            ),
            (
                account(
                    Some(CommunityAccelerationDto {
                        device_limit: Some(3),
                        ..on(Some("sharing"), 0, None)
                    }),
                    None,
                ),
                Access::Unknown,
                Line {
                    count: 3,
                    ..Line::new("communityAccelDevicesFull")
                },
            ),
            (
                account(Some(off(None)), None),
                Access::Off,
                Line::new("communityAccelOff"),
            ),
            (
                account(Some(off(Some(0))), None),
                Access::Off,
                Line::new("communityAccelOffWhileSharing"),
            ),
            (
                account(Some(off(Some(150))), None),
                Access::Off,
                Line {
                    minutes: 90,
                    ..Line::new("communityAccelOffRate")
                },
            ),
        ];
        for (input, access, line) in cases {
            assert_eq!(acceleration_line(&input), (access, line));
        }
    }

    #[test]
    fn sharing_statuses() {
        let status = |counted, reason: Option<&str>, sharing, blocked| {
            sharing_status(&CommunityStateDto {
                signed_in: true,
                sharing,
                account: Some(account(
                    Some(CommunityAccelerationDto {
                        counted_as_sharing: counted,
                        not_counted_reason: reason.map(str::to_owned),
                        ..CommunityAccelerationDto::default()
                    }),
                    blocked,
                )),
                ..CommunityStateDto::default()
            })
        };
        let preparing = Some((false, "communityStatusPreparing"));
        assert_eq!(
            status(true, None, true, None),
            Some((true, "communityStatusSharing"))
        );
        assert_eq!(
            status(false, Some("paused"), true, None),
            Some((false, "communityStatusPaused"))
        );
        assert_eq!(status(false, Some("unproven"), true, None), preparing);
        assert_eq!(status(false, None, true, None), preparing);
        assert_eq!(status(true, None, false, None), None);
        assert_eq!(status(true, None, true, Some("banned")), None);
    }

    #[test]
    fn the_month_is_read_again_until_it_moves_on() {
        assert_eq!(reset_wait(5000, 2000, 3), Some((4000, 0)));
        assert_eq!(reset_wait(5000, 5000, 0), Some((60_000, 1)));
        assert_eq!(reset_wait(5000, 9000, 4), Some((960_000, 5)));
        assert_eq!(reset_wait(5000, 9000, 5), None);
    }

    #[test]
    fn durations() {
        assert_eq!(
            [0, 59, 60, 61].map(|minutes| duration_line(minutes).0),
            [
                "communityMinutes",
                "communityMinutes",
                "communityHours",
                "communityHoursMinutes"
            ]
        );
    }

    #[test]
    fn a_limit_outside_the_choices_stays_selectable() {
        assert_eq!(limit_choices(&[1, 5, 0], 5), [1, 5, 0]);
        assert_eq!(limit_choices(&[1, 5, 0], 3), [1, 3, 5, 0]);
        assert_eq!(limit_choices(&[1, 5, 0], 9), [1, 5, 9, 0]);
        assert_eq!(limit_choices(&[1, 5], 9), [1, 5, 9]);
    }
}
