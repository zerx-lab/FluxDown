#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use serde_json::json;

use super::*;

const OPEN: UserLimits = UserLimits {
    enabled: true,
    bytes_per_sec: 2_000_000,
    daily_bytes: 1000,
};

fn usage(dir: &Path) -> Arc<Usage> {
    Arc::new(Usage::open(dir.join("uploaded.json")).unwrap())
}

fn limits(dir: &Path) -> Limits {
    let limits = Limits::new(usage(dir), RateCap::default());
    limits.set_user(OPEN);
    limits.set_operator(&json!({ "version": 1, "role": "full" }));
    limits
}

fn now(limits: &Limits) -> Status {
    *limits.status.borrow()
}

#[test]
fn nothing_is_uploaded_until_the_user_and_the_operator_allow_it() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits::new(usage(dir.path()), RateCap::default());
    limits.set_operator(&json!({ "version": 1, "role": "full" }));
    assert_eq!(now(&limits), Status::Off);
    limits.set_user(OPEN);
    assert_eq!(now(&limits), Status::Open);
    for refused in [
        json!({ "version": 2, "role": "full" }),
        json!({ "version": 1, "role": "downloadOnly" }),
        json!({ "version": 1 }),
        json!({ "version": 1, "role": "full", "transfer": { "allowOnVpn": "x" } }),
        json!(null),
    ] {
        limits.set_operator(&refused);
        assert_eq!(now(&limits), Status::Paused(PausedBy::Other), "{refused}");
    }
}

#[test]
fn an_unknown_condition_pauses_only_where_the_operator_cares() {
    let dir = tempfile::tempdir().unwrap();
    let limits = limits(dir.path());
    let strict = json!({ "version": 1, "role": "full", "transfer": {
        "allowMetered": false, "allowOnBattery": false, "allowOnVpn": false,
        "minFreeDiskBytes": 100
    } });
    let known = Conditions {
        metered: Some(false),
        on_battery: Some(false),
        vpn: Some(false),
        free_disk_bytes: Some(100),
    };
    let cases = [
        (
            Conditions {
                metered: None,
                ..known
            },
            PausedBy::Metered,
        ),
        (
            Conditions {
                on_battery: None,
                ..known
            },
            PausedBy::Battery,
        ),
        (Conditions { vpn: None, ..known }, PausedBy::Vpn),
        (
            Conditions {
                free_disk_bytes: None,
                ..known
            },
            PausedBy::Disk,
        ),
    ];
    for (conditions, reason) in cases {
        limits.set_conditions(conditions);
        assert_eq!(now(&limits), Status::Open, "{reason:?}");
        limits.set_operator(&strict);
        assert_eq!(now(&limits), Status::Paused(reason));
        limits.set_operator(&json!({ "version": 1, "role": "full" }));
    }
    limits.set_operator(&strict);
    limits.set_conditions(known);
    assert_eq!(now(&limits), Status::Open);
    // 已知在用流量、电池或 VPN 时，运营者允许也暂停。
    limits.set_operator(&json!({ "version": 1, "role": "full" }));
    limits.set_conditions(Conditions {
        metered: Some(true),
        ..known
    });
    assert_eq!(now(&limits), Status::Paused(PausedBy::Metered));
}

#[test]
fn the_daily_amount_survives_a_restart_and_only_the_user_limits_it() {
    let dir = tempfile::tempdir().unwrap();
    let before = limits(dir.path());
    before.count(999);
    assert_eq!(now(&before), Status::Open);
    before.save().unwrap();
    let after = limits(dir.path());
    after.count(1);
    assert_eq!(now(&after), Status::Paused(PausedBy::DailyLimit));
    after.book().usage.amount().today.day -= 1;
    after.refresh();
    assert_eq!(now(&after), Status::Open);
    after.count(999);
    after.set_operator(&json!({ "version": 1, "role": "full",
        "transfer": { "dailyUploadBytes": 500, "maxUploadBytesPerSec": 300_000 } }));
    assert_eq!(now(&after), Status::Open);
    assert_eq!(after.offer().0, OPEN.bytes_per_sec);
    after.set_user(UserLimits {
        daily_bytes: 0,
        ..OPEN
    });
    // 不限期间过了一天：昨天的不算，今天的在改回有限时仍然算。
    after.book().usage.amount().today.day -= 1;
    after.count(1_000_000_000);
    assert_eq!(now(&after), Status::Open);
    after.set_user(OPEN);
    assert_eq!(now(&after), Status::Paused(PausedBy::DailyLimit));
}

#[test]
fn sessions_divide_the_rate_and_one_more_than_offered_is_served() {
    let dir = tempfile::tempdir().unwrap();
    let limits = limits(dir.path());
    limits.set_operator(&json!({ "version": 1, "role": "full",
        "transfer": { "maxConcurrentUploads": 1 } }));
    let first = limits.enter().unwrap();
    assert_eq!(limits.cap.get(), 2_000_000);
    let second = limits.enter().unwrap();
    assert_eq!(limits.cap.get(), 1_000_000);
    assert!(limits.enter().is_none());
    drop(first);
    assert_eq!(limits.cap.get(), 2_000_000);
    drop(second);
    assert!(limits.enter().is_some());
}

#[test]
fn windows_may_last_into_the_next_day() {
    let at = |weekday, minute| Moment {
        day: 1,
        weekday,
        minute,
    };
    let night = Window {
        days: 0b100_0000,
        start_minute: 22 * 60,
        end_minute: 6 * 60,
    };
    assert!(night.contains(at(6, 23 * 60)));
    assert!(night.contains(at(0, 5 * 60)), "周日晚开始，周一早晨结束");
    assert!(!night.contains(at(0, 6 * 60)));
    assert!(!night.contains(at(0, 23 * 60)));
    let day = Window {
        days: 1,
        start_minute: 60,
        end_minute: 120,
    };
    assert!(day.contains(at(0, 60)) && !day.contains(at(0, 120)) && !day.contains(at(1, 60)));
}
