//! 同账号设备版本对比：受信任设备名册（`CloudDevicesChanged`）里近 30 天活跃的其他设备，版本与本机
//! 不一致时投影成 `SyncStatusDto` 的升级提示（`outdated_devices` / `newer_app_version`）。

use std::sync::Arc;

use fluxdown_protocol::{AgentEvent, CloudDevice, ServiceEvent, SyncOutdatedDeviceDto};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::SyncService;
use crate::event_hub::AgentEventHub;
use crate::update::is_newer;

/// 只对比最近活跃过的设备：久未上线的旧设备不该一直提示。
const ACTIVE_WINDOW_DAYS: i64 = 30;
const DAY_MS: i64 = 86_400_000;

/// 升级提示：版本低于本机（或未上报版本）的设备，以及高于本机的最高版本。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct VersionNotice {
    pub outdated: Vec<SyncOutdatedDeviceDto>,
    pub newer: Option<String>,
}

/// 按设备名册计算升级提示。`today` = 自 Unix 纪元起的天数。版本不可解析（开发版等）的设备不参与对比。
pub(super) fn version_notice(devices: &[CloudDevice], current: &str, today: i64) -> VersionNotice {
    let mut notice = VersionNotice::default();
    for device in devices
        .iter()
        .filter(|device| !device.is_current && recently_active(device, today))
    {
        let version = device
            .app_version
            .as_deref()
            .map(str::trim)
            .filter(|version| !version.is_empty());
        let Some(version) = version else {
            notice.outdated.push(SyncOutdatedDeviceDto {
                name: device_label(device),
                app_version: None,
            });
            continue;
        };
        if is_newer(current, version).unwrap_or(false) {
            notice.outdated.push(SyncOutdatedDeviceDto {
                name: device_label(device),
                app_version: Some(version.to_owned()),
            });
        } else if is_newer(version, current).unwrap_or(false)
            && notice
                .newer
                .as_deref()
                .is_none_or(|best| is_newer(version, best).unwrap_or(false))
        {
            notice.newer = Some(version.to_owned());
        }
    }
    notice
}

/// 在线，或最近一次在线在窗口内；云端没给可解析的时间时按活跃处理（宁可多提示一次）。
fn recently_active(device: &CloudDevice, today: i64) -> bool {
    device.is_online
        || rfc3339_day(&device.last_seen_at)
            .is_none_or(|day| today.saturating_sub(day) <= ACTIVE_WINDOW_DAYS)
}

fn device_label(device: &CloudDevice) -> String {
    [
        Some(device.name.as_str()),
        device.platform.as_deref(),
        Some(device.device_id.as_str()),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|label| !label.is_empty())
    .unwrap_or("?")
    .to_owned()
}

/// RFC 3339 时间戳的日期部分 → 自 Unix 纪元起的天数（UTC 日期，忽略时区偏移带来的 ±1 天）。
fn rfc3339_day(text: &str) -> Option<i64> {
    let date = text.trim().get(..10)?;
    let mut parts = date.split('-');
    let year = parts.next()?.parse::<i64>().ok()?;
    let month = parts.next()?.parse::<i64>().ok()?;
    let day = parts.next()?.parse::<i64>().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

/// 公历日期 → 自 1970-01-01 起的天数（Howard Hinnant 算法）。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

impl SyncService {
    /// 跟随设备名册更新升级提示（登录 / 设备上下线 / 改版本都会重发名册）。
    pub(super) async fn watch_peer_versions(self: Arc<Self>, cancel: CancellationToken) {
        let mut events = self.events.subscribe();
        let mut devices = self
            .events
            .inspect(|snapshot| snapshot.cloud_devices.clone());
        loop {
            self.apply_peer_versions(&devices).await;
            devices = tokio::select! {
                _ = cancel.cancelled() => return,
                next = next_cloud_devices(&mut events, &self.events) => match next {
                    Some(devices) => devices,
                    None => return,
                },
            };
        }
    }

    async fn apply_peer_versions(&self, devices: &[CloudDevice]) {
        let today = self.cloud.server_now_ms().div_euclid(DAY_MS);
        let notice = version_notice(devices, fluxdown_protocol::APP_VERSION, today);
        let mut state = self.state.lock().await;
        if state.sync.outdated_devices == notice.outdated
            && state.sync.newer_app_version == notice.newer
        {
            return;
        }
        state.sync.outdated_devices = notice.outdated;
        state.sync.newer_app_version = notice.newer;
        self.events
            .publish(AgentEvent::SyncChanged(state.sync.clone()));
    }
}

/// 下一份设备名册；接收端滞后时读快照里的当前名册，事件中心关闭时返回 `None`。
async fn next_cloud_devices(
    events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>,
    hub: &AgentEventHub,
) -> Option<Vec<CloudDevice>> {
    loop {
        match events.recv().await {
            Ok(frame) => {
                if let ServiceEvent::Agent(AgentEvent::CloudDevicesChanged(devices)) = &frame.event
                {
                    return Some(devices.clone());
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                return Some(hub.inspect(|snapshot| snapshot.cloud_devices.clone()));
            }
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: i64 = 20_000; // 2024-10-04

    fn device(name: &str, version: Option<&str>, last_seen: &str) -> CloudDevice {
        CloudDevice {
            id: name.to_owned(),
            device_id: format!("{name}-id"),
            name: name.to_owned(),
            platform: Some("macos".to_owned()),
            created_at: String::new(),
            last_seen_at: last_seen.to_owned(),
            last_ip: None,
            app_version: version.map(str::to_owned),
            is_online: false,
            is_current: false,
            default_save_dir: None,
            path_style: None,
        }
    }

    #[test]
    fn civil_days_match_known_dates() {
        assert_eq!(rfc3339_day("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(rfc3339_day("2024-10-04T12:00:00+08:00"), Some(TODAY));
        assert_eq!(rfc3339_day("2000-03-01"), Some(11_017));
        assert_eq!(rfc3339_day("garbage"), None);
        assert_eq!(rfc3339_day("2024-13-01"), None);
    }

    #[test]
    fn older_and_unreported_devices_are_outdated_and_the_highest_newer_version_wins() {
        let mut current = device("me", Some("0.6.0"), "2024-10-04T00:00:00Z");
        current.is_current = true;
        let devices = [
            current,
            device("old", Some("0.5.2"), "2024-10-01T00:00:00Z"),
            device("legacy", None, ""),
            device("same", Some("0.6.0"), "2024-10-01T00:00:00Z"),
            device("rc", Some("0.7.0-rc.1"), "2024-10-01T00:00:00Z"),
            device("newest", Some("v0.7.0"), "2024-10-03T00:00:00Z"),
            device("dev", Some("dev"), "2024-10-01T00:00:00Z"),
        ];
        let notice = version_notice(&devices, "0.6.0", TODAY);
        assert_eq!(
            notice.outdated,
            vec![
                SyncOutdatedDeviceDto {
                    name: "old".to_owned(),
                    app_version: Some("0.5.2".to_owned()),
                },
                SyncOutdatedDeviceDto {
                    name: "legacy".to_owned(),
                    app_version: None,
                },
            ]
        );
        assert_eq!(notice.newer.as_deref(), Some("v0.7.0"));
    }

    #[test]
    fn long_inactive_devices_are_ignored_unless_online() {
        let stale = device("stale", Some("0.1.0"), "2024-08-01T00:00:00Z");
        let mut online = device("online", Some("0.1.0"), "2024-08-01T00:00:00Z");
        online.is_online = true;
        let notice = version_notice(&[stale, online], "0.6.0", TODAY);
        assert_eq!(notice.outdated.len(), 1);
        assert_eq!(notice.outdated[0].name, "online");
        assert_eq!(notice.newer, None);
    }

    #[test]
    fn blank_names_fall_back_to_platform() {
        let mut nameless = device(" ", Some("0.1.0"), "");
        nameless.name = " ".to_owned();
        let notice = version_notice(&[nameless], "0.6.0", TODAY);
        assert_eq!(notice.outdated[0].name, "macos");
    }
}
